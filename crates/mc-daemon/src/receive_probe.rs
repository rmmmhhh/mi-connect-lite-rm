//! Native-share discovery, phone-initiated physical link, and end-to-end
//! native `miLyraShareTransfer` / `miexpress` file receiving.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, ErrorKind, Write as _};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use crate::HelloRole;
use crate::mesh_initiator::{
    AccountPairFlow, AccountPairRejectStage, AccountPairStep, MeshInitiator, MeshInitiatorStep,
};
use mc_clipboard::codec::{
    BroadcastMessage, ClipPacket, MODULE_ID_MESSAGE_CENTER, SERVICE_NAME as CLIPBOARD_SERVICE,
    TOPIC_NAME as CLIPBOARD_TOPIC_NAME, encode_message_center_clipboard,
};
use mc_clipboard::pasteboard::{NoopPasteboard, Pasteboard, SystemPasteboard};
use mc_clipboard::sync::ClipboardBridge;
use mc_core::notification::{
    AppSubscriptionResult, CODE_SUCCESS, InboundNotifTrans, NOTIFICATION_CONFIG_FILENAME,
    NotificationDeduplicator, NotificationSubscriptionConfig, NotificationSyncState,
    TOPIC_NOTIFI_TRANS, decode_inbound as decode_notif_trans, encode_query_request,
    encode_subscribe_request, encode_unsubscribe_request, is_package_allowed,
    is_valid_package_name, load_or_init_config, stale_subscribed_packages,
};
use mc_discovery::responder::{Responder, Visibility};
use mc_express::live::{ExpressDataServer, StreamEvent, generate_transfer_key};
use mc_identity::account_pair::AccountPairResponder;
use mc_identity::cloud_cert::IdentityCertBundle;
use mc_identity::logical_crypto::RecordKey;
use mc_identity::socket_crypto::{self, FragmentReassembler};
use mc_identity::trust::{
    EVENT_AUTH_RESP, EVENT_BIND_RESP, TrustChannelSession, TrustStep, bytes_to_hex_lower,
    hex_to_bytes,
};
use mc_proto::announce::{self, AccountPairMessage, Announcement, FileAuthRequest};
use mc_proto::channel::{
    self, ChannelPayload, DEFAULT_CHANNEL_MTU, PortRequest, SocketNegotiation,
    SocketNegotiationResponse, StreamEventType, StreamSendMeta, USER_INFO_PLATFORM_MACOS,
    USER_INFO_SYSTEM_DATA,
};
use mc_proto::did::DidShort;
use mc_proto::discovery::ComputerAdvert;
use mc_proto::express::{AppId, FILE_TRANSFER_SERVICE, ServiceName};
use mc_proto::express_frame::{
    ByteStreamChunk, ByteStreamReassembler, Frame as ExpressFrame, Handshake as ExpressHandshake,
    SELECTOR_BYTE_STREAM, SELECTOR_STREAM_SND, StreamRcvBegin, StreamRcvEnd, StreamSend,
};
use mc_proto::file_send::{
    FileInfo, FileSendComplete, FileSendProtocol, FileSendRequest, FileSendRequestResponse,
    TYPE_SEND_COMPLETE, TYPE_SEND_COMPLETE_RESPONSE, TYPE_SEND_REQUEST, TYPE_SEND_REQUEST_RESPONSE,
};
use mc_proto::hello::Hello;
use mc_proto::kcp::{CONV, Command, Segment};
use mc_proto::logical::{self, ConnectionRequest};
use mc_proto::message_center::{STATIC_TOPIC_ID_CLIPBOARD, decode_topics};
use mc_transport::endpoint::{Endpoint, Message, keepalive_request_counter};
use mc_transport::link::{Envelope, KIND_ENCRYPTED};
use ring::rand::{SecureRandom as _, SystemRandom};

const POLL_INTERVAL: Duration = Duration::from_millis(20);
const SHORT_IDLE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(500);
const MDNS_POLL_TIMEOUT: Duration = Duration::ZERO;
const MESH_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
const MESH_OFFLINE_SYNC_DELAY: Duration = Duration::from_millis(80);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const MESH_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const PROBE_CHANNEL_ID: u32 = 1;
const EXPRESS_DATA_CONNECTIONS: i8 = 8;
/// `ChannelPayload::Message` type tag carrying a native `ClipPacket`.
pub(crate) const CLIP_MESSAGE_TYPE: u16 = 1;
const CLIPBOARD_POLL_INTERVAL: Duration = Duration::from_millis(300);

/// Which Lyra service a negotiated channel serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceKind {
    FileTransfer,
    Clipboard,
    Mesh,
    TrustService,
    CameraP2p,
    DistributedHardware,
    Synergy,
}

/// File transfer event emitted by a `pcmanager:synergy` mirror drag-and-drop channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SynergyEvent {
    /// One Mac -> phone dragged file finished sending and was acknowledged by the phone.
    FileSent {
        session_id: u64,
        filename: String,
        bytes: u64,
    },
    /// One Mac -> phone dragged file failed to transfer.
    SendFailed {
        session_id: u64,
        filename: String,
        error: String,
    },
    /// One Phone -> Mac dragged file finished arriving and was staged to `path`.
    FileReceived {
        session_id: u64,
        filename: String,
        path: PathBuf,
        bytes: u64,
    },
}

struct SynergyIncomingStream {
    session_id: u64,
    filename: String,
    total_length: i64,
    received: i64,
    temp_path: PathBuf,
    file: File,
}

pub(crate) fn format_synergy_tag(session_id: u64, count: usize) -> String {
    format!("{{\n    \"sessionId\": {session_id},\n    \"count\": {count}\n}}")
}

pub(crate) fn parse_synergy_session_id(extra: &str) -> u64 {
    serde_json::from_str::<serde_json::Value>(extra)
        .ok()
        .and_then(|val| val.get("sessionId").and_then(serde_json::Value::as_u64))
        .unwrap_or(0)
}

#[derive(Clone, Copy)]
enum PendingTrustKind {
    Bind,
    Auth,
}

struct PendingTrustRequest {
    link_remote: SocketAddr,
    channel_port: u16,
    kind: PendingTrustKind,
}

struct TrustRuntimeState {
    identity_did: String,
    user_id: String,
    rsa_pub_pkcs1: Option<Vec<u8>>,
    touch_id_available: bool,
    next_request_id: u64,
    pending: HashMap<u64, PendingTrustRequest>,
}

impl TrustRuntimeState {
    fn new(identity_did: String, user_id: String) -> Self {
        Self {
            identity_did,
            user_id,
            rsa_pub_pkcs1: None,
            touch_id_available: false,
            next_request_id: 1,
            pending: HashMap::new(),
        }
    }

    fn alloc_request(
        &mut self,
        link_remote: SocketAddr,
        channel_port: u16,
        kind: PendingTrustKind,
    ) -> u64 {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.saturating_add(1);
        self.pending.insert(
            id,
            PendingTrustRequest {
                link_remote,
                channel_port,
                kind,
            },
        );
        id
    }
}

/// How far to advance the phone-initiated exchange.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OfferMode {
    /// Observe incoming offers without replying.
    Observe,
    /// Complete key exchange only.
    ExchangeKeys,
    /// Confirm the logical link without opening file data sockets.
    ConfirmLink,
    /// Advance through full native file transfer.
    ReceiveFiles,
}

/// Summary of one file saved by the native receiver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedFile {
    /// Express stream identifier.
    pub stream_id: i32,
    /// Saved destination path.
    pub path: PathBuf,
    /// Total file size in bytes.
    pub bytes: u64,
    /// SHA-256 digest of the saved file.
    pub sha256: [u8; 32],
}

/// Runtime options for native receiving.
#[allow(clippy::struct_excessive_bools)]
pub struct ReceiveOptions<'a> {
    /// Optional `AppData` template file (`--clone`).
    pub template: Option<&'a Path>,
    /// Local short device ID.
    pub identity: DidShort,
    /// Advertised device name shown in Xiaomi Share.
    pub name: &'a str,
    /// Optional peer IPv4/IPv6 filter.
    pub phone: Option<IpAddr>,
    /// UDP port to bind (`0` for ephemeral).
    pub port: u16,
    /// Optional duration limit (`None` runs until Ctrl-C / SIGTERM).
    pub duration: Option<Duration>,
    /// Stage to advance the offer to.
    pub offer_mode: OfferMode,
    /// Directory where received files are published.
    pub inbox_dir: PathBuf,
    /// Whether to accept incoming `FileSendRequest` offers automatically.
    pub auto_accept: bool,
    /// Whether to serve `com.milink.service:universalClipboard` channels.
    pub clipboard: bool,
    /// When `true`, local pasteboard reads/writes are driven externally via
    /// [`ServiceCommand::PushClipboardText`] and [`crate::NativeEvent::ClipboardReceived`]
    /// using [`NoopPasteboard`] instead of spawning `pbpaste`/`pbcopy`/`osascript`.
    pub external_clipboard: bool,
    /// Whether to advertise `com.milink.service:NotificationTrans` and subscribe
    /// to lock-screen phone notifications over `00150323` `notifi_trans`.
    pub notification_sync: bool,
    /// Whether any Xiaomi device on the LAN can discover this computer via
    /// multicast mDNS and send anonymous file offers. When `false` (default),
    /// multicast announcements are disabled, mDNS replies are sent unicast only
    /// to verified same-account peer IPs, and non-same-account inbound `Hello`
    /// frames are ignored.
    pub discoverable_by_everyone: bool,
    /// Optional Xiaomi-signed certificate bundle enabling `00 41 0e` advertising
    /// and same-account `AccountPairHandshake` (`trust_level = 10`).
    pub identity_bundle: Option<IdentityCertBundle>,
}

/// Control commands sent to a running receiver loop (typically via `mc-ffi`).
#[derive(Debug, Clone)]
pub enum ServiceCommand {
    /// Initiates or refreshes an outbound same-account `00150323` `MessageCenter`
    /// mesh connection on the receiver's single bound UDP socket.
    ConnectMesh(SocketAddr),
    /// Snapshot of all currently synchronized peer IDs, including when one
    /// of several active links has expired without a global disconnect.
    ListSyncedMeshes(std::sync::mpsc::Sender<Vec<String>>),
    /// Closes any proactive outbound `00150323` mesh state.
    DisconnectMesh,
    /// Pushes a host-observed local clipboard update immediately to synced peers.
    PushClipboardText(String),
    /// Synchronizes local Touch ID availability and cached RSA-2048 public key (270B DER hex)
    /// used by `MiTrustService` status queries (`578 -> 577`).
    UpdateTrustCapability {
        /// Optional lowercase hex of the 270-byte PKCS#1 RSA public key (`None` if unbound).
        rsa_pub_pkcs1_hex: Option<String>,
        /// Whether macOS Touch ID is currently available on this host.
        touch_id_available: bool,
    },
    /// Delivers the host's response to an earlier [`crate::NativeEvent::TrustAuthRequest`].
    SubmitTrustResponse {
        /// Correlation ID from [`crate::NativeEvent::TrustAuthRequest`].
        request_id: u64,
        /// Whether key generation (`bind`) or Touch ID signing (`auth`) succeeded.
        ok: bool,
        /// Lowercase hex 270B RSA pubkey (`bind`) or 256B RSA signature (`auth`).
        data_hex: String,
        /// Error code sent back to the phone when `ok == false` (e.g. `2` = user cancelled).
        error_code: i32,
    },
    /// Enables or disables lock-screen phone notification sync (`notifi_trans`) at runtime.
    SetNotificationSync {
        /// Whether lock-screen notification sync should be active.
        enabled: bool,
    },
    /// Reloads `notification-apps.json` from the per-user `mcl` configuration
    /// directory, unsubscribing removed packages
    /// and re-subscribing the updated list on any synced mesh link.
    ReloadNotificationConfig,
    /// Apply source selection without closing clipboard sessions.
    SetNotificationSources(mc_core::notification::NotificationSources),
    /// Update application filters without restarting unrelated device sessions.
    SetNotificationProfiles(mc_core::notification::NotificationProfiles),
    /// Updates the destination directory used for incoming file transfers
    /// without restarting the receiver or dropping active peers.
    SetInboxDir(PathBuf),
    /// Enables or disables interactive user approval for incoming file offers.
    SetTransferApproval {
        /// When `true`, incoming `FileSendRequest` offers emit
        /// [`crate::NativeEvent::FileTransferApprovalRequested`] and wait for
        /// [`ServiceCommand::RespondFileOffer`] instead of auto-accepting.
        require_approval: bool,
    },
    /// Responds to a pending [`crate::NativeEvent::FileTransferApprovalRequested`].
    RespondFileOffer {
        /// Correlation ID from the approval request event.
        offer_id: u64,
        /// `true` to accept and start receiving; `false` to reject.
        accept: bool,
    },
    /// Adds a verified same-account peer IP to the mDNS responder's unicast
    /// allowlist (used when `discoverable_by_everyone` is disabled so peers
    /// found via active mDNS/BLE scans can discover this host).
    AllowPeerIp(std::net::IpAddr),
}

/// Default path to the user-editable JSON notification subscription list
/// (`notification-apps.json` in the per-user `mcl` configuration directory).
#[must_use]
pub fn notification_config_path() -> PathBuf {
    crate::config::Config::default_path().with_file_name(NOTIFICATION_CONFIG_FILENAME)
}

const NOTIFY_INITIAL_SUBSCRIBE_DELAY: Duration = Duration::from_millis(400);
const NOTIFY_RETRY_INTERVAL: Duration = Duration::from_secs(4);
const NOTIFY_MAX_RETRIES: u8 = 15;

struct NotificationRuntimeState {
    profiles: mc_core::notification::NotificationProfiles,
    sources: mc_core::notification::NotificationSources,
    enabled: bool,
    config_path: PathBuf,
    config: NotificationSubscriptionConfig,
    config_error: Option<String>,
    state: NotificationSyncState,
    dedup: NotificationDeduplicator,
    next_subscribe_at: Option<Instant>,
    retry_attempts: u8,
}

impl NotificationRuntimeState {
    fn allows(&self, did: &str) -> bool {
        self.enabled && self.sources.includes(did)
    }

    fn new(enabled: bool, config_path: PathBuf) -> Self {
        let mut runtime = Self {
            profiles: mc_core::notification::NotificationProfiles::default(),
            sources: mc_core::notification::NotificationSources::default(),
            enabled,
            config_path,
            config: NotificationSubscriptionConfig::default(),
            config_error: None,
            state: if enabled {
                NotificationSyncState::WaitingMesh
            } else {
                NotificationSyncState::Disabled
            },
            dedup: NotificationDeduplicator::default(),
            next_subscribe_at: None,
            retry_attempts: 0,
        };
        if enabled {
            let _ = runtime.reload_config();
        }
        runtime
    }

    fn reload_config(&mut self) -> Result<(), String> {
        match load_or_init_config(&self.config_path) {
            Ok(cfg) => {
                self.config = cfg;
                self.config_error = None;
                Ok(())
            }
            Err(err) => {
                let msg = err.to_string();
                eprintln!("notification config load failed: {msg}");
                self.config_error = Some(msg.clone());
                Err(msg)
            }
        }
    }

    fn emit_state(&self, peer_did: &str, on_event: Option<&dyn Fn(crate::NativeEvent)>) {
        let Some(cb) = on_event else {
            return;
        };
        let (state, subscribed_count, message) = match &self.state {
            NotificationSyncState::Disabled => ("disabled", 0, String::new()),
            NotificationSyncState::WaitingMesh => ("waiting_mesh", 0, String::new()),
            NotificationSyncState::Subscribing => ("subscribing", 0, String::new()),
            NotificationSyncState::AwaitingPhonePermission => (
                "awaiting_phone_permission",
                0,
                "请在手机上点击允许同步通知".to_owned(),
            ),
            NotificationSyncState::SwitchOff => (
                "switch_off",
                0,
                "手机端互联互通或跨设备通知开关未开启".to_owned(),
            ),
            NotificationSyncState::Active { subscribed_count } => {
                ("active", *subscribed_count, String::new())
            }
            NotificationSyncState::Error { message } => ("error", 0, message.clone()),
        };
        cb(crate::NativeEvent::NotificationSyncStateChanged {
            peer_did: peer_did.to_owned(),
            state: state.to_owned(),
            subscribed_count,
            message,
        });
    }

    fn schedule_subscribe(&mut self, delay: Duration) {
        if self.enabled {
            self.retry_attempts = 0;
            self.next_subscribe_at = Some(Instant::now() + delay);
        }
    }
}

/// Runs the independent native Lyra receiver until `duration` expires or a stop signal arrives.
pub fn run_with_options(options: &ReceiveOptions<'_>) -> Result<(), Box<dyn std::error::Error>> {
    let stop = super::install_signal_flag().map_err(io::Error::other)?;
    run_with_stop(options, &stop, None)?;
    Ok(())
}

/// Runs the independent native Lyra receiver with an explicit stop flag and optional event callback.
pub fn run_with_stop(
    options: &ReceiveOptions<'_>,
    stop: &std::sync::atomic::AtomicBool,
    on_event: Option<&dyn Fn(crate::NativeEvent)>,
) -> Result<LoopSummary, Box<dyn std::error::Error>> {
    run_with_stop_and_commands(options, stop, None, on_event)
}

fn build_receiver_txt_record(
    options: &ReceiveOptions<'_>,
    port: u16,
) -> Result<mc_proto::discovery::TxtRecord, Box<dyn std::error::Error>> {
    if let Some(template) = options.template {
        return Ok(super::computer_txt(
            template,
            options.identity,
            options.name,
            Some(port),
        )?);
    }
    if let Some(bundle) = &options.identity_bundle {
        let advert = ComputerAdvert::with_account(
            options.identity,
            bundle.uid_hash_bytes(),
            options.name,
            port,
        );
        let device_type = u8::try_from(bundle.device_type)
            .ok()
            .filter(|&dt| mc_proto::discovery::is_computer_device_type(dt))
            .unwrap_or_else(mc_proto::platform::lyra_device_type);
        return Ok(super::computer_record_with_device_type(
            &advert,
            options.identity,
            options.name,
            device_type,
        ));
    }
    let advert = ComputerAdvert::without_account(options.identity, options.name, port);
    Ok(super::computer_record(
        &advert,
        options.identity,
        options.name,
    ))
}

/// Runs the independent native Lyra receiver with an explicit stop flag, optional control
/// command receiver, and optional event callback.
pub fn run_with_stop_and_commands(
    options: &ReceiveOptions<'_>,
    stop: &std::sync::atomic::AtomicBool,
    commands: Option<&Receiver<ServiceCommand>>,
    on_event: Option<&dyn Fn(crate::NativeEvent)>,
) -> Result<LoopSummary, Box<dyn std::error::Error>> {
    // Resolve the advertised name once so mDNS, Hello, file responses and the
    // same-account mesh all report the same identity. Windows falls back to the
    // real computer name when the caller left it blank; macOS keeps the input.
    let effective_name = crate::platform::effective_device_name(options.name);
    let options = with_effective_name(options, &effective_name);
    let socket = UdpSocket::bind(("0.0.0.0", options.port))?;
    socket.set_read_timeout(Some(IDLE_POLL_INTERVAL))?;
    let port = socket.local_addr()?.port();
    let record = build_receiver_txt_record(&options, port)?;
    let mut responder = Responder::with_timeout(options.identity, record, MDNS_POLL_TIMEOUT)?;
    responder.set_visibility(if options.discoverable_by_everyone {
        Visibility::Everyone
    } else {
        Visibility::SameAccountOnly {
            account_hash: options
                .identity_bundle
                .as_ref()
                .map(IdentityCertBundle::uid_hash_bytes),
        }
    });
    if let Err(error) = responder.announce() {
        eprintln!("<- mDNS initial announce warning: {error}");
    }
    let peer = options
        .phone
        .map_or_else(|| "any Xiaomi device".to_owned(), |phone| phone.to_string());
    let account_label = options
        .identity_bundle
        .as_ref()
        .map_or("off", |b| b.uid_hash_hex.as_str());
    let visibility_label = if options.discoverable_by_everyone {
        "everyone"
    } else {
        "same-account-only"
    };
    println!(
        "Advertising {:?} ({}, account {}, visibility {}); listening on UDP {port} for {peer} (inbox {}, clipboard {})",
        options.name,
        options.identity,
        account_label,
        visibility_label,
        options.inbox_dir.display(),
        if options.clipboard {
            if options.external_clipboard {
                "external"
            } else {
                "on"
            }
        } else {
            "off"
        }
    );
    if let Some(cb) = on_event {
        cb(crate::NativeEvent::ServerStarted {
            port,
            did: options.identity.to_text(),
            account_hash: options
                .identity_bundle
                .as_ref()
                .map_or_else(|| "0000".to_owned(), |b| b.uid_hash_hex.clone()),
        });
    }

    let summary = if options.clipboard && options.external_clipboard {
        let mut bridge = ClipboardBridge::new(options.identity.to_text(), NoopPasteboard::new())?;
        run_udp_loop_with_clipboard_and_events(
            &socket,
            Some(&mut responder),
            &options,
            Some(&mut bridge),
            stop,
            commands,
            on_event,
        )?
    } else {
        let mut bridge = if options.clipboard {
            Some(ClipboardBridge::new_best_effort(
                options.identity.to_text(),
                SystemPasteboard::new(),
            ))
        } else {
            None
        };
        run_udp_loop_with_clipboard_and_events(
            &socket,
            Some(&mut responder),
            &options,
            bridge.as_mut(),
            stop,
            commands,
            on_event,
        )?
    };
    let _ = responder.withdraw();
    println!(
        "{} phone-initiated link(s), {} kind-17 control message(s), {} file(s) saved",
        summary.greeted, summary.control, summary.saved_total
    );
    Ok(summary)
}

/// Clones the runtime options with the resolved device name substituted.
fn with_effective_name<'a>(options: &'a ReceiveOptions<'_>, name: &'a str) -> ReceiveOptions<'a> {
    ReceiveOptions {
        name,
        template: options.template,
        identity: options.identity,
        phone: options.phone,
        port: options.port,
        duration: options.duration,
        offer_mode: options.offer_mode,
        inbox_dir: options.inbox_dir.clone(),
        auto_accept: options.auto_accept,
        clipboard: options.clipboard,
        external_clipboard: options.external_clipboard,
        notification_sync: options.notification_sync,
        discoverable_by_everyone: options.discoverable_by_everyone,
        identity_bundle: options.identity_bundle.clone(),
    }
}

/// Summary counters returned by the native receiver loop.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LoopSummary {
    /// Number of phone-initiated Hello sessions greeted.
    pub greeted: u32,
    /// Number of Kind-17 control messages processed.
    pub control: u32,
    /// Total number of received files saved to disk.
    pub saved_total: usize,
}

/// Core UDP receive loop without a clipboard bridge (used by file-transfer tests).
#[cfg(test)]
pub(crate) fn run_udp_loop(
    socket: &UdpSocket,
    responder: Option<&mut Responder>,
    options: &ReceiveOptions<'_>,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<LoopSummary, Box<dyn std::error::Error>> {
    run_udp_loop_with_clipboard::<SystemPasteboard>(socket, responder, options, None, stop)
}

#[cfg(test)]
pub(crate) fn run_udp_loop_with_clipboard<P: Pasteboard>(
    socket: &UdpSocket,
    responder: Option<&mut Responder>,
    options: &ReceiveOptions<'_>,
    clipboard: Option<&mut ClipboardBridge<P>>,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<LoopSummary, Box<dyn std::error::Error>> {
    run_udp_loop_with_clipboard_and_events(socket, responder, options, clipboard, stop, None, None)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn process_command<P: Pasteboard>(
    cmd: ServiceCommand,
    socket: &UdpSocket,
    now: u32,
    options: &ReceiveOptions<'_>,
    inbox_dir: &mut PathBuf,
    require_approval: &mut bool,
    links: &mut HashMap<SocketAddr, Link>,
    trust_state: &mut TrustRuntimeState,
    notif_state: &mut NotificationRuntimeState,
    clipboard: Option<&mut ClipboardBridge<P>>,
    on_event: Option<&dyn Fn(crate::NativeEvent)>,
) {
    match cmd {
        ServiceCommand::ListSyncedMeshes(reply) => {
            let _ = reply.send(
                links
                    .values()
                    .filter(|link| {
                        !link.peer_did.is_empty()
                            && link.mesh.as_ref().is_some_and(|mesh| mesh.synced)
                    })
                    .map(|link| link.peer_did.to_ascii_uppercase())
                    .collect(),
            );
        }
        ServiceCommand::ConnectMesh(peer) => {
            let Some(bundle) = options.identity_bundle.as_ref() else {
                if let Some(cb) = on_event {
                    cb(crate::NativeEvent::ClipboardFailed {
                        error: "同账号剪贴板同步需要先完成小米账号登录与证书签发".to_owned(),
                    });
                }
                return;
            };
            if let Some(existing) = links.get_mut(&peer) {
                existing.keepalive_enabled = true;
                if let Some(mesh) = &existing.mesh {
                    if mesh.synced {
                        if let Some(cb) = on_event {
                            cb(crate::NativeEvent::MeshSynced {
                                peer_did: existing.peer_did.clone(),
                            });
                        }
                        if notif_state.allows(&existing.peer_did)
                            && !matches!(notif_state.state, NotificationSyncState::Active { .. })
                        {
                            notif_state.schedule_subscribe(NOTIFY_INITIAL_SUBSCRIBE_DELAY);
                        }
                        return;
                    }
                    if mesh.pending_sync.is_some() {
                        // Offline-to-SyncFrame delay is already armed; avoid
                        // replacing the link with a redundant Hello.
                        return;
                    }
                }
            }
            let mut endpoint = Endpoint::new();
            let hello = HelloRole::Initiator.build_for_bundle(
                options.identity,
                options.name,
                &bundle.uid_hash_hex,
                Some(bundle),
            );
            match endpoint
                .send_datagrams(&hello.to_bytes(), now)
                .map_err(|e| e.to_string())
                .and_then(|dgrams| send(socket, peer, dgrams).map_err(|e| e.to_string()))
            {
                Ok(()) => {
                    println!(
                        "-> hello to {peer} ({}, account {}) on shared UDP socket",
                        options.name, bundle.uid_hash_hex
                    );
                    links.insert(
                        peer,
                        Link {
                            endpoint,
                            remote: peer,
                            peer_did: String::new(),
                            peer_account_hash: bundle.uid_hash_hex.clone(),
                            last_seen: Instant::now(),
                            keepalive_enabled: true,
                            last_ping: Instant::now(),
                            offer: OfferStage::Idle,
                            outbound_mesh: Some(OutboundMeshStage::Hello),
                            outbound_synergy: None,
                            next_local_seq: 1,
                            channel_sockets: Vec::new(),
                            mesh: None,
                            mesh_disconnected: false,
                        },
                    );
                }
                Err(error) => {
                    if let Some(cb) = on_event {
                        cb(crate::NativeEvent::ClipboardFailed {
                            error: format!("发起 00150323 剪贴板握手失败: {error}"),
                        });
                    }
                }
            }
        }
        ServiceCommand::DisconnectMesh => {
            if let Some(bundle) = options.identity_bundle.as_ref() {
                for session in links.values_mut() {
                    let inbound: Vec<(u64, u64, u64)> = session
                        .channel_sockets
                        .iter()
                        .filter(|ch| {
                            ch.service_kind != ServiceKind::FileTransfer && ch.logical_tx != 0
                        })
                        .map(|ch| (ch.logical_tx, ch.local_seq, ch.peer_seq))
                        .collect();
                    for (ch_tx, ch_local, ch_peer) in inbound {
                        let frame =
                            mc_proto::announce::build_disconnect_with_seq(ch_tx, ch_local, ch_peer);
                        if let Ok(dgrams) = session.endpoint.send_datagrams(&frame, now) {
                            let _ = send(socket, session.remote, dgrams);
                        }
                    }
                    let mesh_ids = session
                        .mesh
                        .as_ref()
                        .filter(|m| m.synced && m.account_peer.is_some())
                        .map(|m| (m.tx, m.local_seq, u64::from(m.peer_seq)));
                    if mesh_ids.is_some() {
                        let _ = session.send_mesh_offline_notify(socket, now, options.name, bundle);
                    }
                    if let Some((mesh_tx, mesh_local, mesh_peer)) = mesh_ids
                        && mesh_tx != 0
                    {
                        let frame = mc_proto::announce::build_disconnect_with_seq(
                            mesh_tx, mesh_local, mesh_peer,
                        );
                        if let Ok(dgrams) = session.endpoint.send_datagrams(&frame, now) {
                            let _ = send(socket, session.remote, dgrams);
                        }
                    }
                }
            }
            if notif_state.enabled {
                notif_state.state = NotificationSyncState::WaitingMesh;
                notif_state.next_subscribe_at = None;
                notif_state.emit_state("", on_event);
            }
            links.retain(|_, session| {
                session.keepalive_enabled = false;
                session.outbound_mesh = None;
                session.mesh = None;
                session
                    .channel_sockets
                    .retain(|ch| ch.service_kind == ServiceKind::FileTransfer);
                !session.channel_sockets.is_empty()
            });
        }
        ServiceCommand::PushClipboardText(text) => {
            if let Some(bridge) = clipboard
                && let Some(pkt) = bridge.push_local_text(&text)
            {
                for session in links.values_mut() {
                    session.broadcast_clip_packet(socket, now, &pkt, on_event);
                }
            }
        }
        ServiceCommand::UpdateTrustCapability {
            rsa_pub_pkcs1_hex,
            touch_id_available,
        } => {
            apply_trust_capability(
                links.values_mut(),
                trust_state,
                rsa_pub_pkcs1_hex.as_deref(),
                touch_id_available,
            );
        }
        ServiceCommand::SubmitTrustResponse {
            request_id,
            ok,
            data_hex,
            error_code,
        } => {
            let _ = apply_submit_trust_response(
                links.iter_mut(),
                trust_state,
                now,
                request_id,
                ok,
                &data_hex,
                error_code,
            );
        }
        ServiceCommand::SetNotificationSync { .. } | ServiceCommand::SetNotificationSources(_) => {
            let was_enabled = notif_state.enabled;
            let previous = notif_state.sources.clone();
            match cmd {
                ServiceCommand::SetNotificationSync { enabled } => notif_state.enabled = enabled,
                ServiceCommand::SetNotificationSources(sources) => notif_state.sources = sources,
                _ => unreachable!(),
            }
            if notif_state.enabled
                && !was_enabled
                && let Err(message) = notif_state.reload_config()
            {
                notif_state.state = NotificationSyncState::Error { message };
                notif_state.next_subscribe_at = None;
                notif_state.emit_state("", on_event);
                return;
            }
            let mut any = false;
            let mut added = false;
            for session in links.values_mut() {
                let did = &session.peer_did;
                let old = was_enabled && previous.includes(did);
                let new = notif_state.allows(did);
                let Some(mesh) = session.mesh.as_mut() else {
                    continue;
                };
                if let Some(pending) = mesh.pending_sync.as_mut() {
                    pending.notification_sync = new;
                }
                if !mesh.synced || mesh.account_peer.is_none() {
                    continue;
                }
                any |= new;
                if old == new {
                    continue;
                }
                mesh.app_query = None;
                mesh.notifications_denied = false;
                mesh.reactive_unsub_sent.clear();
                let subscription = std::mem::take(&mut mesh.subscription);
                if new {
                    added = true;
                    notif_state.state = NotificationSyncState::Subscribing;
                    notif_state.emit_state(did, on_event);
                } else {
                    let packages = if subscription.packages.is_empty() {
                        notif_state
                            .profiles
                            .config_for(did, &notif_state.config)
                            .enabled_packages()
                    } else {
                        subscription.packages
                    };
                    for batch in packages.chunks(NOTIFICATION_BATCH) {
                        let _ = session.send_notification_topic(
                            socket,
                            now,
                            options.identity,
                            &encode_unsubscribe_request(batch),
                        );
                    }
                }
                if let Some(bundle) = options.identity_bundle.as_ref() {
                    let _ = session.send_mesh_sync_update(socket, now, options.name, bundle, new);
                }
            }
            if added {
                notif_state.schedule_subscribe(NOTIFY_INITIAL_SUBSCRIBE_DELAY);
            }
            if !any {
                notif_state.state = if notif_state.enabled {
                    NotificationSyncState::WaitingMesh
                } else {
                    NotificationSyncState::Disabled
                };
                notif_state.next_subscribe_at = None;
                notif_state.retry_attempts = 0;
                notif_state.emit_state("", on_event);
            }
        }
        ServiceCommand::ReloadNotificationConfig | ServiceCommand::SetNotificationProfiles(_) => {
            let previous_profiles = match cmd {
                ServiceCommand::SetNotificationProfiles(next) => {
                    Some(std::mem::replace(&mut notif_state.profiles, next))
                }
                _ => None,
            };
            if previous_profiles.is_none()
                && let Err(message) = notif_state.reload_config()
            {
                if notif_state.enabled {
                    notif_state.state = NotificationSyncState::Error { message };
                    notif_state.next_subscribe_at = None;
                    notif_state.emit_state("", on_event);
                }
                return;
            }
            if !notif_state.enabled {
                return;
            }

            let mut any_synced = false;
            let mut peer_did = String::new();
            for session in links.values_mut() {
                let key = session.peer_did.to_ascii_uppercase();
                if !notif_state.allows(&key)
                    || previous_profiles
                        .as_ref()
                        .is_some_and(|old| old.0.get(&key) == notif_state.profiles.0.get(&key))
                {
                    continue;
                }
                let config = notif_state.profiles.config_for(&key, &notif_state.config);
                let next_enabled = config.enabled_packages();

                if session
                    .mesh
                    .as_ref()
                    .is_some_and(|m| m.synced && m.account_peer.is_some())
                {
                    if !next_enabled.is_empty() || config.include_recent_apps {
                        any_synced = true;
                        peer_did.clone_from(&session.peer_did);
                    }
                    let removed: Vec<String> = {
                        let mesh = session.mesh.as_mut().unwrap();
                        mesh.app_query = None;
                        mesh.notifications_denied = false;
                        mesh.reactive_unsub_sent.clear();
                        let previous = std::mem::take(&mut mesh.subscription);
                        if config.include_recent_apps {
                            Vec::new()
                        } else {
                            previous
                                .packages
                                .into_iter()
                                .filter(|pkg| !next_enabled.contains(pkg))
                                .collect()
                        }
                    };
                    for batch in removed.chunks(NOTIFICATION_BATCH) {
                        let unsub = encode_unsubscribe_request(batch);
                        let _ =
                            session.send_notification_topic(socket, now, options.identity, &unsub);
                    }
                    if next_enabled.is_empty() && !config.include_recent_apps {
                        let query = encode_query_request();
                        let _ =
                            session.send_notification_topic(socket, now, options.identity, &query);
                    }
                } else if let Some(mesh) = session.mesh.as_mut() {
                    mesh.app_query = None;
                    mesh.notifications_denied = false;
                    mesh.subscription = Subscription::default();
                    mesh.reactive_unsub_sent.clear();
                }
            }
            if any_synced {
                notif_state.state = NotificationSyncState::Subscribing;
                notif_state.schedule_subscribe(Duration::from_millis(100));
                notif_state.emit_state(&peer_did, on_event);
            }
        }
        ServiceCommand::SetInboxDir(next_dir) => {
            inbox_dir.clone_from(&next_dir);
            for session in links.values_mut() {
                for ch in &mut session.channel_sockets {
                    if ch.service_kind == ServiceKind::FileTransfer {
                        ch.inbox_dir.clone_from(&next_dir);
                        if let Some(server) = &mut ch.express_server {
                            server.set_inbox_dir(next_dir.clone());
                        }
                    }
                }
            }
        }
        ServiceCommand::SetTransferApproval {
            require_approval: next,
        } => {
            *require_approval = next;
            for session in links.values_mut() {
                for ch in &mut session.channel_sockets {
                    if ch.service_kind == ServiceKind::FileTransfer {
                        ch.set_require_approval(next);
                    }
                }
            }
        }
        ServiceCommand::RespondFileOffer { offer_id, accept } => {
            for session in links.values_mut() {
                for ch in &mut session.channel_sockets {
                    if ch
                        .pending_file_offer
                        .as_ref()
                        .is_some_and(|pending| pending.offer_id == offer_id)
                    {
                        if let Err(error) = ch.respond_pending_file_offer(now, accept) {
                            eprintln!("-> failed to respond to file offer {offer_id}: {error}");
                        }
                        return;
                    }
                }
            }
        }
        ServiceCommand::AllowPeerIp(_) => {
            // Handled directly on the mDNS Responder in the main loop.
        }
    }
}

fn apply_trust_capability<'a>(
    links: impl Iterator<Item = &'a mut Link>,
    trust_state: &mut TrustRuntimeState,
    rsa_pub_pkcs1_hex: Option<&str>,
    touch_id_available: bool,
) {
    let decoded = rsa_pub_pkcs1_hex
        .filter(|s| !s.is_empty())
        .and_then(|hex| hex_to_bytes(hex).ok());
    trust_state.rsa_pub_pkcs1.clone_from(&decoded);
    trust_state.touch_id_available = touch_id_available;
    for session in links {
        for ch in &mut session.channel_sockets {
            if let Some(ts) = &mut ch.trust_session {
                ts.update_capability(decoded.clone(), touch_id_available);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_submit_trust_response<'a>(
    mut links: impl Iterator<Item = (&'a SocketAddr, &'a mut Link)>,
    trust_state: &mut TrustRuntimeState,
    now: u32,
    request_id: u64,
    ok: bool,
    data_hex: &str,
    error_code: i32,
) -> bool {
    let Some(pending) = trust_state.pending.remove(&request_id) else {
        eprintln!("<- MiTrustService SubmitTrustResponse request_id={request_id} not found");
        return false;
    };
    let Some((_, session)) = links.find(|(addr, _)| **addr == pending.link_remote) else {
        return false;
    };
    let Some(ch) = session
        .channel_sockets
        .iter_mut()
        .find(|c| c.socket.local_addr().ok().map(|a| a.port()) == Some(pending.channel_port))
    else {
        return false;
    };
    let (Some(peer), Some(ts)) = (ch.remote, ch.trust_session.as_mut()) else {
        return false;
    };
    let reply = if ok {
        match (pending.kind, hex_to_bytes(data_hex)) {
            (PendingTrustKind::Bind, Ok(pk)) => match ts.complete_bind(&pk) {
                Ok(json_reply) => {
                    trust_state.rsa_pub_pkcs1 = Some(pk);
                    json_reply
                }
                Err(err) => {
                    eprintln!("<- trust complete_bind failed: {err}");
                    TrustChannelSession::build_error_reply(EVENT_BIND_RESP, -1)
                }
            },
            (PendingTrustKind::Auth, Ok(sig)) => match ts.complete_auth(&sig) {
                Ok(json_reply) => json_reply,
                Err(err) => {
                    eprintln!("<- trust complete_auth failed: {err}");
                    TrustChannelSession::build_error_reply(EVENT_AUTH_RESP, -1)
                }
            },
            (kind, Err(err)) => {
                eprintln!("<- invalid host trust hex response: {err}");
                let ev = match kind {
                    PendingTrustKind::Bind => EVENT_BIND_RESP,
                    PendingTrustKind::Auth => EVENT_AUTH_RESP,
                };
                TrustChannelSession::build_error_reply(ev, -1)
            }
        }
    } else {
        ts.clear_pending();
        let ev = match pending.kind {
            PendingTrustKind::Bind => EVENT_BIND_RESP,
            PendingTrustKind::Auth => EVENT_AUTH_RESP,
        };
        TrustChannelSession::build_error_reply(ev, error_code)
    };
    if let Err(err) = ch.send_express_frame(peer, now, reply.as_bytes()) {
        eprintln!("-> failed to send MiTrustService response: {err}");
    } else {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&reply)
            && let Some(ev) = parsed.get("event_name").and_then(serde_json::Value::as_i64)
        {
            println!("-> MiTrustService submitted reply event={ev} id={request_id} ok={ok}");
        }
        if let Ok(dgrams) = ch.endpoint.flush_datagrams(now) {
            let _ = send(&ch.socket, peer, dgrams);
        }
    }
    session.last_seen = Instant::now();
    true
}

// Resolves packages to subscribe to from the JSON config (and optionally merges
// phone recent apps without blocking KCP or clipboard polling).
fn query_notification_apps(
    options: &ReceiveOptions<'_>,
    peer: SocketAddr,
    config: &NotificationSubscriptionConfig,
) -> Receiver<Vec<String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    if !config.include_recent_apps {
        let _ = tx.send(config.enabled_packages());
        return rx;
    }
    let config = config.clone();
    let opts = crate::native_mirror::MirrorOptions {
        identity: options.identity,
        name: options.name.to_owned(),
        peer,
        identity_bundle: options.identity_bundle.clone(),
        width: 0,
        height: 0,
        duration: None,
        trust_rsa_pub_pkcs1: None,
        touch_id_available: false,
        inbox_dir: None,
        on_file_received: None,
        file_router: None,
        sync_clipboard: false,
    };
    std::thread::spawn(move || {
        let recent = crate::native_mirror::query_recent(&opts).unwrap_or_else(|err| {
            eprintln!("notification recent apps query failed: {err}");
            Vec::new()
        });
        let _ = tx.send(config.merged_packages(recent.into_iter().map(|app| app.package)));
    });
    rx
}

/// Core UDP receive loop shared by `run_with_stop`, `native-serve`, and loopback tests.
pub(crate) fn run_udp_loop_with_clipboard_and_events<P: Pasteboard>(
    socket: &UdpSocket,
    responder: Option<&mut Responder>,
    options: &ReceiveOptions<'_>,
    clipboard: Option<&mut ClipboardBridge<P>>,
    stop: &std::sync::atomic::AtomicBool,
    commands: Option<&Receiver<ServiceCommand>>,
    on_event: Option<&dyn Fn(crate::NativeEvent)>,
) -> Result<LoopSummary, Box<dyn std::error::Error>> {
    run_receiver(
        socket,
        responder,
        options,
        clipboard,
        stop,
        commands,
        on_event,
        &notification_config_path(),
        query_notification_apps,
    )
}

#[allow(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::unnecessary_wraps
)]
fn run_receiver<P: Pasteboard>(
    socket: &UdpSocket,
    mut responder: Option<&mut Responder>,
    options: &ReceiveOptions<'_>,
    mut clipboard: Option<&mut ClipboardBridge<P>>,
    stop: &std::sync::atomic::AtomicBool,
    commands: Option<&Receiver<ServiceCommand>>,
    on_event: Option<&dyn Fn(crate::NativeEvent)>,
    config_path: &Path,
    app_query: fn(
        &ReceiveOptions<'_>,
        SocketAddr,
        &NotificationSubscriptionConfig,
    ) -> Receiver<Vec<String>>,
) -> Result<LoopSummary, Box<dyn std::error::Error>> {
    const MAX_CONCURRENT_LINKS: usize = 16;

    let started = Instant::now();
    let mut last_clip_poll = Instant::now();
    let mut last_clip_poll_err: Option<String> = None;
    let mut inbox_dir = options.inbox_dir.clone();
    let mut require_approval = false;
    let mut links: HashMap<SocketAddr, Link> = HashMap::new();
    let mut trust_state = TrustRuntimeState::new(
        options.identity.to_text(),
        options
            .identity_bundle
            .as_ref()
            .map_or_else(String::new, |b| b.user_id.clone()),
    );
    let mut notif_state =
        NotificationRuntimeState::new(options.notification_sync, config_path.to_path_buf());
    if let Some(message) = notif_state.config_error.clone() {
        notif_state.state = NotificationSyncState::Error { message };
    }
    notif_state.emit_state("", on_event);
    let mut summary = LoopSummary::default();
    let mut buffer = [0; 4096];
    let idle_interval = if options.duration.is_some() {
        SHORT_IDLE_POLL_INTERVAL
    } else {
        IDLE_POLL_INTERVAL
    };
    let _ = socket.set_read_timeout(Some(idle_interval));
    let mut idle_timeout_active = true;
    while options
        .duration
        .is_none_or(|limit| started.elapsed() < limit)
        && !stop.load(Ordering::Relaxed)
    {
        if let Some(resp) = responder.as_deref_mut() {
            let _ = resp.announce_if_due();
            let _ = resp.poll();
        }
        let now = super::link_tick(started);
        if let Some(rx) = commands {
            while let Ok(cmd) = rx.try_recv() {
                match &cmd {
                    ServiceCommand::ConnectMesh(peer) => {
                        if let Some(resp) = responder.as_deref_mut() {
                            resp.allow_peer_ip(peer.ip());
                        }
                    }
                    ServiceCommand::AllowPeerIp(ip) => {
                        if let Some(resp) = responder.as_deref_mut() {
                            resp.allow_peer_ip(*ip);
                        }
                    }
                    _ => {}
                }
                process_command(
                    cmd,
                    socket,
                    now,
                    options,
                    &mut inbox_dir,
                    &mut require_approval,
                    &mut links,
                    &mut trust_state,
                    &mut notif_state,
                    clipboard.as_deref_mut(),
                    on_event,
                );
            }
        }
        let should_poll_clip =
            !options.external_clipboard && last_clip_poll.elapsed() >= CLIPBOARD_POLL_INTERVAL;
        let clip_pkt = if should_poll_clip {
            last_clip_poll = Instant::now();
            let any_clip_ready = links.values().any(|session| {
                session.mesh.as_ref().is_some_and(|m| m.synced)
                    || session.channel_sockets.iter().any(|ch| {
                        ch.service_kind == ServiceKind::Clipboard
                            && ch.negotiated
                            && ch.remote.is_some()
                    })
            });
            if any_clip_ready && let Some(bridge) = clipboard.as_deref_mut() {
                match bridge.poll_local() {
                    Ok(Some(pkt)) => {
                        last_clip_poll_err = None;
                        Some(pkt)
                    }
                    Ok(None) => {
                        last_clip_poll_err = None;
                        None
                    }
                    Err(error) => {
                        let msg = error.to_string();
                        if last_clip_poll_err.as_deref() != Some(msg.as_str()) {
                            emit_diagnostic(
                                on_event,
                                format!("<- failed to read local clipboard: {msg}"),
                            );
                            last_clip_poll_err = Some(msg);
                        }
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        if notif_state.enabled
            && notif_state
                .next_subscribe_at
                .is_some_and(|due| Instant::now() >= due)
        {
            if notif_state.retry_attempts >= NOTIFY_MAX_RETRIES {
                notif_state.next_subscribe_at = None;
                notif_state.state = NotificationSyncState::Error {
                    message: "订阅超时，请确认手机授权后重新开启通知同步".to_owned(),
                };
                notif_state.emit_state("", on_event);
                continue;
            }
            if let Some(message) = notif_state.config_error.clone() {
                notif_state.next_subscribe_at = None;
                notif_state.state = NotificationSyncState::Error { message };
                notif_state.emit_state("", on_event);
                continue;
            }
            let mut sent_peer = None;
            let mut pending = false;
            let mut missing_apps = false;
            let mut send_failed = false;
            for session in links.values_mut() {
                if !notif_state.allows(&session.peer_did) {
                    continue;
                }

                let Some(mesh) = session
                    .mesh
                    .as_mut()
                    .filter(|m| m.synced && m.account_peer.is_some())
                else {
                    continue;
                };
                if mesh.subscription.terminal {
                    continue;
                }
                if mesh.subscription.packages.is_empty() {
                    let config = notif_state
                        .profiles
                        .config_for(&session.peer_did, &notif_state.config);
                    if !config.include_recent_apps
                        && config.enabled_packages().is_empty()
                        && notif_state
                            .profiles
                            .0
                            .contains_key(&session.peer_did.to_ascii_uppercase())
                    {
                        mesh.subscription.terminal = true;
                        continue;
                    }
                    let rx = mesh
                        .app_query
                        .get_or_insert_with(|| app_query(options, session.remote, &config));
                    match rx.try_recv() {
                        Err(std::sync::mpsc::TryRecvError::Empty) => {
                            pending = true;
                            continue;
                        }
                        result => {
                            mesh.app_query = None;
                            mesh.subscription.packages = result.unwrap_or_default();
                            if mesh.subscription.packages.is_empty() {
                                missing_apps = true;
                                continue;
                            }
                        }
                    }
                }
                if mesh.subscription.current().is_empty() {
                    continue;
                }
                let sub_payload = encode_subscribe_request(mesh.subscription.current());
                match session.send_notification_topic(socket, now, options.identity, &sub_payload) {
                    Ok(()) => {
                        sent_peer = Some(session.peer_did.clone());
                        println!(
                            "-> mesh 00150323 sent notifi_trans sub to {}",
                            session.peer_did
                        );
                    }
                    Err(error) => {
                        send_failed = true;
                        eprintln!(
                            "-> mesh 00150323 failed to send notifi_trans sub to {}: {error}",
                            session.peer_did
                        );
                    }
                }
            }
            if let Some(peer_did) = sent_peer {
                notif_state.retry_attempts = notif_state.retry_attempts.saturating_add(1);
                if !matches!(
                    notif_state.state,
                    NotificationSyncState::AwaitingPhonePermission
                        | NotificationSyncState::Active { .. }
                ) {
                    notif_state.state = NotificationSyncState::Subscribing;
                    notif_state.emit_state(&peer_did, on_event);
                }
                notif_state.next_subscribe_at = Some(Instant::now() + NOTIFY_RETRY_INTERVAL);
            } else if pending {
                notif_state.next_subscribe_at = Some(Instant::now() + Duration::from_millis(100));
            } else if missing_apps {
                notif_state.next_subscribe_at = None;
                notif_state.state = NotificationSyncState::Error {
                    message: "请在设备的应用列表中勾选至少一个应用".to_owned(),
                };
                notif_state.emit_state("", on_event);
            } else if send_failed {
                // A transient send error previously cleared next_subscribe_at
                // and left the UI on "subscribing" forever until a new mesh
                // sync happened. Keep retrying within the normal bound.
                notif_state.retry_attempts = notif_state.retry_attempts.saturating_add(1);
                notif_state.next_subscribe_at = Some(Instant::now() + NOTIFY_RETRY_INTERVAL);
            } else {
                notif_state.next_subscribe_at = None;
                if matches!(notif_state.state, NotificationSyncState::Subscribing) {
                    notif_state.state = NotificationSyncState::WaitingMesh;
                    notif_state.emit_state("", on_event);
                }
            }
        }

        let mut expired = Vec::new();
        for (&remote, session) in &mut links {
            if let Err(error) = session.flush_pending_mesh_sync(
                socket,
                now,
                options.name,
                options.identity_bundle.as_ref(),
                &mut notif_state,
                on_event,
            ) {
                eprintln!("-> failed to send deferred mesh SyncFrame to {remote}: {error}");
            }
            let active_file_only_link = session.mesh.is_none()
                && session.outbound_mesh.is_none()
                && session.channel_sockets.iter().any(|ch| {
                    ch.service_kind == ServiceKind::FileTransfer
                        && !ch.active_transfer_streams.is_empty()
                });
            if session.keepalive_enabled
                && !active_file_only_link
                && session.last_ping.elapsed() >= MESH_KEEPALIVE_INTERVAL
            {
                let own = session.endpoint.take_counter();
                let ping = Endpoint::keepalive_envelope(&Endpoint::build_ping(own));
                if let Ok(dgrams) = session.endpoint.send_datagrams(&ping, now) {
                    let _ = send(socket, session.remote, dgrams);
                }
                session.last_ping = Instant::now();
            }
            let channel_active = session.poll_channel_socket(
                now,
                &mut trust_state,
                clipboard.as_deref_mut(),
                on_event,
            );
            if channel_active {
                session.last_seen = Instant::now();
            }
            for ch in &mut session.channel_sockets {
                if !ch.received_files.is_empty() {
                    if let Some(cb) = on_event {
                        for file in &ch.received_files {
                            let filename = file
                                .path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("file")
                                .to_owned();
                            cb(crate::NativeEvent::FileReceived {
                                stream_id: file.stream_id,
                                path: file.path.display().to_string(),
                                filename,
                                bytes: file.bytes,
                                sha256_hex: hex_digest(&file.sha256),
                            });
                        }
                    }
                    summary.saved_total += ch.received_files.len();
                    ch.received_files.clear();
                }
            }
            if let Some(pkt) = &clip_pkt {
                session.broadcast_clip_packet(socket, now, pkt, on_event);
            }
            let idle_limit = if session.keepalive_enabled {
                MESH_IDLE_TIMEOUT
            } else {
                IDLE_TIMEOUT
            };
            if session.last_seen.elapsed() >= idle_limit || session.flush(socket, started).is_err()
            {
                expired.push(remote);
            }
        }
        for remote in expired {
            if let Some(removed) = links.remove(&remote) {
                // A 60 s temporary file/probe link may expire while a separate
                // synced clipboard Mesh is perfectly healthy. Only the last
                // synced Mesh going away may clear the host's global state.
                if !has_synced_mesh(&links) {
                    if let Some(cb) = on_event {
                        cb(crate::NativeEvent::PeerDisconnected {
                            peer_did: removed.peer_did,
                        });
                    }
                    if notif_state.enabled {
                        notif_state.state = NotificationSyncState::WaitingMesh;
                        notif_state.next_subscribe_at = None;
                        notif_state.emit_state("", on_event);
                    }
                }
            }
        }

        let want_idle = links.values().all(|session| {
            session.channel_sockets.is_empty()
                && matches!(session.offer, OfferStage::Idle)
                && session.outbound_mesh.is_none()
                && session
                    .mesh
                    .as_ref()
                    .is_none_or(|mesh| mesh.pending_sync.is_none())
                && !session.endpoint.has_pending_work()
        });
        if want_idle != idle_timeout_active {
            idle_timeout_active = want_idle;
            let _ = socket.set_read_timeout(Some(if want_idle {
                idle_interval
            } else {
                POLL_INTERVAL
            }));
        }

        let (length, from) = match socket.recv_from(&mut buffer) {
            Ok(packet) => packet,
            Err(error) => {
                // A single peer/network hiccup must never terminate a
                // long-lived receiver. In particular Windows reports a queued
                // ICMP port-unreachable as WSAECONNRESET (10054) on the next
                // recv_from of a UDP socket after sending to a retired peer.
                if !crate::udp_recv_error_is_benign(&error) {
                    eprintln!("<- UDP receive error (receiver keeps listening): {error}");
                    // Avoid spinning on a persistent socket failure.
                    std::thread::sleep(Duration::from_millis(50));
                }
                continue;
            }
        };
        if length <= 1 && from.ip().is_loopback() {
            continue;
        }
        if options.phone.is_some_and(|phone| from.ip() != phone) {
            continue;
        }
        let datagram = &buffer[..length];
        let now = super::link_tick(started);

        if let Some((mut endpoint, hello)) = incoming_hello(datagram, now) {
            let same_account = options.identity_bundle.as_ref().is_some_and(|bundle| {
                hello
                    .device
                    .account_hash
                    .eq_ignore_ascii_case(&bundle.uid_hash_hex)
            });
            if !options.discoverable_by_everyone && !same_account {
                println!(
                    "<- ignored non-same-account hello from {from} (id {}, account {}, visibility same-account-only)",
                    hello.device.device_id, hello.device.account_hash
                );
                continue;
            }
            if same_account && let Some(resp) = responder.as_deref_mut() {
                resp.allow_peer_ip(from.ip());
            }
            summary.greeted += 1;
            println!(
                "<- phone initiated hello from {from} (id {}, account {})",
                hello.device.device_id, hello.device.account_hash
            );
            let account_hash = options
                .identity_bundle
                .as_ref()
                .map_or("0000", |b| b.uid_hash_hex.as_str());
            if let Some(cb) = on_event {
                cb(crate::NativeEvent::PeerConnected {
                    peer_did: hello.device.device_id.clone(),
                    peer_addr: from.to_string(),
                    same_account,
                    device_type: u8::try_from(hello.device.device_type)
                        .ok()
                        .filter(|&dt| dt != 0),
                });
            }
            let response = HelloRole::Responder.build_for_bundle(
                options.identity,
                options.name,
                account_hash,
                options.identity_bundle.as_ref(),
            );
            let response_datagrams = match endpoint.send_datagrams(&response.to_bytes(), now) {
                Ok(datagrams) => datagrams,
                Err(error) => {
                    eprintln!("<- failed to build hello response for {from}: {error}");
                    continue;
                }
            };
            if let Err(error) = send(socket, from, response_datagrams) {
                // The phone retries its Hello; never let one unreachable peer
                // stop the receiver for every other device.
                eprintln!("<- failed to send hello response to {from}: {error}");
                continue;
            }
            if links.len() >= MAX_CONCURRENT_LINKS
                && !links.contains_key(&from)
                && let Some(oldest) = links
                    .iter()
                    .min_by_key(|(_, link)| link.last_seen)
                    .map(|(addr, _)| *addr)
            {
                links.remove(&oldest);
            }
            links.insert(
                from,
                Link {
                    endpoint,
                    remote: from,
                    peer_did: hello.device.device_id,
                    peer_account_hash: hello.device.account_hash,
                    last_seen: Instant::now(),
                    keepalive_enabled: same_account,
                    last_ping: Instant::now(),
                    offer: OfferStage::Idle,
                    outbound_mesh: None,
                    outbound_synergy: None,
                    next_local_seq: 1,
                    channel_sockets: Vec::new(),
                    mesh: None,
                    mesh_disconnected: false,
                },
            );
        } else if let Some(session) = links.get_mut(&from) {
            let messages = match session.endpoint.receive(datagram, now) {
                Ok(messages) => messages,
                Err(error) => {
                    eprintln!("<- ignored an invalid transport packet from {from}: {error}");
                    continue;
                }
            };
            let ctx = InboundContext {
                socket,
                now,
                local_name: options.name,
                offer_mode: options.offer_mode,
                inbox_dir: &inbox_dir,
                synergy_staging_dir: None,
                auto_accept: options.auto_accept,
                identity_bundle: options.identity_bundle.as_ref(),
                trust_state: &trust_state,
                on_event,
            };
            let mut message_error = None;
            for message in messages {
                match session.handle_message(
                    &message,
                    &ctx,
                    &mut notif_state,
                    clipboard.as_deref_mut(),
                ) {
                    Ok(handled) => summary.control += u32::from(handled),
                    Err(error) => {
                        message_error = Some(error);
                        break;
                    }
                }
            }
            for ch in &mut session.channel_sockets {
                if ch.service_kind == ServiceKind::FileTransfer {
                    ch.set_require_approval(require_approval);
                }
            }
            if let Some(error) = message_error {
                // A send/protocol error belongs to this peer link, not to the
                // receiver. Drop the link (the UI can reconnect it) and keep
                // serving every other device.
                eprintln!("<- dropping link from {from} after message error: {error}");
                let peer_did = session.peer_did.clone();
                links.remove(&from);
                if !has_synced_mesh(&links) {
                    if let Some(cb) = on_event {
                        cb(crate::NativeEvent::PeerDisconnected { peer_did });
                    }
                    if notif_state.enabled {
                        notif_state.state = NotificationSyncState::WaitingMesh;
                        notif_state.next_subscribe_at = None;
                        notif_state.emit_state("", on_event);
                    }
                }
                continue;
            }
            let mesh_disconnected = std::mem::take(&mut session.mesh_disconnected);
            let disconnected_peer_did = session.peer_did.clone();
            session.last_seen = Instant::now();
            let _ = session.flush(socket, started);
            if mesh_disconnected {
                // A logical disconnect applies to one logical connection only.
                // Other file-transfer primaries can expire (or be closed) while
                // a clipboard Mesh is healthy; never clear the host's global
                // mesh state while another synced Mesh is still alive.
                let other_mesh_active = has_synced_mesh_elsewhere(&links, from);
                if !other_mesh_active {
                    if let Some(cb) = on_event {
                        cb(crate::NativeEvent::PeerDisconnected {
                            peer_did: disconnected_peer_did,
                        });
                    }
                    if notif_state.enabled {
                        notif_state.state = NotificationSyncState::WaitingMesh;
                        notif_state.next_subscribe_at = None;
                        notif_state.emit_state("", on_event);
                    }
                }
            }
        }
    }
    Ok(summary)
}

// Keep callbacks inline. HyperOS returned empty extensions for batches of 40.
const NOTIFICATION_BATCH: usize = 10;
const MAX_REACTIVE_UNSUB: usize = 256;

#[derive(Default)]
struct Subscription {
    packages: Vec<String>,
    offset: usize,
    confirmed: usize,
    query_sent: bool,
    terminal: bool,
}

impl Subscription {
    fn current(&self) -> &[String] {
        &self.packages[self.offset..self.packages.len().min(self.offset + NOTIFICATION_BATCH)]
    }

    fn acknowledge(
        &mut self,
        code: i32,
        results: &[AppSubscriptionResult],
    ) -> Option<NotificationSyncState> {
        let batch = self.current();
        if batch.is_empty() {
            return None;
        }
        let state = NotificationSyncState::on_subscribe_callback(code, results);
        let NotificationSyncState::Active { .. } = state else {
            return Some(state);
        };
        // Ignore a delayed reply from a previous batch after a retry.
        if !results.is_empty() && !results.iter().any(|r| batch.contains(&r.package_name)) {
            return None;
        }
        let confirmed = batch
            .iter()
            .filter(|name| {
                results.iter().any(|r| {
                    r.package_name == **name
                        && r.result_code == mc_core::notification::APP_RESULT_SUCCESS
                })
            })
            .count();
        self.offset += batch.len();
        self.confirmed += confirmed;
        Some(if self.offset == self.packages.len() {
            NotificationSyncState::Active {
                subscribed_count: self.confirmed,
            }
        } else {
            NotificationSyncState::Subscribing
        })
    }
}

struct PendingMeshSync {
    due: Instant,
    notification_sync: bool,
    emit_synced: bool,
}

struct MeshChannel {
    app_query: Option<Receiver<Vec<String>>>,
    subscription: Subscription,
    notifications_denied: bool,
    reactive_unsub_sent: HashSet<String>,
    account_peer: Option<DidShort>,
    tx: u64,
    local_seq: u64,
    peer_seq: u8,
    mc_seq: u8,
    key: Box<RecordKey>,
    synced: bool,
    pending_sync: Option<PendingMeshSync>,
}

enum OutboundMeshStage {
    Hello,
    Handshake(MeshInitiator),
}

enum OutboundSynergyStage {
    OfferAck {
        tx: u64,
        local_seq: u64,
        session_id: u64,
        paths: Vec<PathBuf>,
        event_tx: std::sync::mpsc::Sender<SynergyEvent>,
    },
    AccountPair {
        flow: crate::mesh_initiator::AccountPairFlow,
        session_id: u64,
        paths: Vec<PathBuf>,
        event_tx: std::sync::mpsc::Sender<SynergyEvent>,
    },
    LogiResp {
        tx: u64,
        local_seq: u64,
        peer_seq: u8,
        session_id: u64,
        paths: Vec<PathBuf>,
        event_tx: std::sync::mpsc::Sender<SynergyEvent>,
        key: Box<RecordKey>,
        transport_key_bytes: [u8; 32],
    },
    PortResp {
        session_id: u64,
        paths: Vec<PathBuf>,
        event_tx: std::sync::mpsc::Sender<SynergyEvent>,
        key: Box<RecordKey>,
        transport_key_bytes: [u8; 32],
    },
}

struct Link {
    endpoint: Endpoint,
    remote: SocketAddr,
    peer_did: String,
    peer_account_hash: String,
    last_seen: Instant,
    keepalive_enabled: bool,
    last_ping: Instant,
    offer: OfferStage,
    outbound_mesh: Option<OutboundMeshStage>,
    outbound_synergy: Option<OutboundSynergyStage>,
    next_local_seq: u64,
    channel_sockets: Vec<ChannelSocket>,
    mesh: Option<MeshChannel>,
    /// Set when an incoming `LOGI_CONN_DISCONNECT` (`category = 4`) clears
    /// this link's `00150323` Mesh. The receiver loop turns it into a single
    /// global disconnect only when no other synced Mesh remains.
    mesh_disconnected: bool,
}

fn disconnect_matches(frame: &Announcement, tx: u64, local_seq: u64, peer_seq: u64) -> bool {
    if frame.sent_at == 0 && frame.sequence == 0 && frame.dest_sequence == 0 {
        return true;
    }
    (tx != 0 && frame.sent_at == tx)
        || (peer_seq != 0 && frame.sequence == peer_seq)
        || (local_seq != 0 && frame.dest_sequence == local_seq)
}

fn has_synced_mesh(links: &HashMap<SocketAddr, Link>) -> bool {
    links
        .values()
        .any(|session| session.mesh.as_ref().is_some_and(|mesh| mesh.synced))
}

fn has_synced_mesh_elsewhere(links: &HashMap<SocketAddr, Link>, remote: SocketAddr) -> bool {
    links.iter().any(|(addr, session)| {
        *addr != remote && session.mesh.as_ref().is_some_and(|mesh| mesh.synced)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IncomingFilePolicy {
    Disabled,
    Reject,
    AutoAccept,
    RequireApproval,
}

impl IncomingFilePolicy {
    const fn from_flags(receive_files: bool, auto_accept: bool, require_approval: bool) -> Self {
        if !receive_files {
            Self::Disabled
        } else if !auto_accept {
            Self::Reject
        } else if require_approval {
            Self::RequireApproval
        } else {
            Self::AutoAccept
        }
    }

    const fn accepts_express_handshake(self) -> bool {
        !matches!(self, Self::Disabled)
    }
}

struct ChannelSocket {
    socket: UdpSocket,
    endpoint: Endpoint,
    transport_key: RecordKey,
    remote: Option<SocketAddr>,
    service_kind: ServiceKind,
    logical_tx: u64,
    local_seq: u64,
    peer_seq: u64,
    negotiated: bool,
    pending_handshake_at: Option<Instant>,
    peer_mtu: usize,
    file_policy: IncomingFilePolicy,
    pending_file_offer: Option<PendingFileOffer>,
    inbox_dir: PathBuf,
    reassembler: FragmentReassembler,
    byte_stream: ByteStreamReassembler,
    /// Sequence number shared by every outbound `MiExpress` control reply on
    /// this channel, including `ByteStream`, `StreamRcvBegin` and `StreamRcvEnd`.
    next_control_serial: i32,
    express_server: Option<ExpressDataServer>,
    received_files: Vec<ReceivedFile>,
    completed_tasks: usize,
    /// The accepted `FileSendRequest` manifest. It is an advisory identity map
    /// used to recognize retries, never a whitelist: some phone builds expose
    /// different names or sizes in the manifest and the actual stream.
    transfer_manifest: Option<IncomingTransfer>,
    /// Active stream id -> matching manifest entry, when one was recognized.
    active_transfer_streams: HashMap<i32, Option<usize>>,
    /// Stream ids already published for the current task, including streams
    /// whose manifest metadata could not be matched.
    completed_transfer_streams: HashMap<i32, Option<usize>>,
    trust_session: Option<TrustChannelSession>,
    hardware_inbox: std::collections::VecDeque<Vec<u8>>,
    synergy_incoming: HashMap<i32, SynergyIncomingStream>,
    synergy_events: std::collections::VecDeque<SynergyEvent>,
}

struct PendingFileOffer {
    offer_id: u64,
    peer: SocketAddr,
    request: FileSendRequest,
}

static NEXT_FILE_OFFER_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

struct IncomingTransfer {
    task_id: String,
    files: Vec<FileInfo>,
    saved: Vec<bool>,
}

impl IncomingTransfer {
    fn new(task_id: String, files: Vec<FileInfo>) -> Self {
        let saved = vec![false; files.len()];
        Self {
            task_id,
            files,
            saved,
        }
    }

    /// Finds the best manifest entry a `TlvStreamSnd` belongs to.
    ///
    /// Exact identity is preferred, but metadata differences are common for
    /// document providers (for example a manifest size of zero while the
    /// stream carries the real size). Those are only weaker matching signals,
    /// not reasons to reject a valid transfer.
    fn match_stream(&self, send: &StreamSend) -> Option<usize> {
        let same_size = |file: &FileInfo| {
            send.content_length < 0 || i64::try_from(file.size).ok() == Some(send.content_length)
        };
        let same_id = |file: &FileInfo| !send.extra.is_empty() && file.id == send.extra;
        let same_name = |file: &FileInfo| same_filename(&file.name, &send.filename);
        let choose = |predicate: &dyn Fn(&FileInfo) -> bool| {
            let mut saved = None;
            for (index, file) in self.files.iter().enumerate() {
                if predicate(file) {
                    if !self.saved[index] {
                        return Some(index);
                    }
                    saved.get_or_insert(index);
                }
            }
            saved
        };

        choose(&|file| same_id(file) && same_size(file))
            .or_else(|| choose(&|file| same_name(file) && same_size(file)))
            .or_else(|| choose(&same_id))
            .or_else(|| choose(&same_name))
    }
}

fn same_filename(left: &str, right: &str) -> bool {
    fn basename(raw: &str) -> &str {
        raw.rsplit(['/', '\\'])
            .find(|part| !part.is_empty())
            .unwrap_or(raw)
            .trim()
    }

    let left = basename(left);
    let right = basename(right);
    !left.is_empty() && left.eq_ignore_ascii_case(right)
}

struct InboundContext<'a> {
    socket: &'a UdpSocket,
    now: u32,
    local_name: &'a str,
    offer_mode: OfferMode,
    inbox_dir: &'a Path,
    /// Optional staging directory for `synergy` drag-out streams. The mirror
    /// primary accepts ordinary share files directly in the user's inbox but
    /// keeps synergy files staged until the mirror window publishes them.
    synergy_staging_dir: Option<&'a Path>,
    auto_accept: bool,
    identity_bundle: Option<&'a IdentityCertBundle>,
    trust_state: &'a TrustRuntimeState,
    on_event: Option<&'a dyn Fn(crate::NativeEvent)>,
}

struct NotificationRoute<'a> {
    peer_did: &'a str,
    peer_addr: &'a str,
    identity_bundle: Option<&'a IdentityCertBundle>,
    on_event: Option<&'a dyn Fn(crate::NativeEvent)>,
}

fn handle_phone_notification<P: Pasteboard>(
    mesh: &mut MeshChannel,
    msg: mc_core::notification::PhoneNotification,
    notif_state: &mut NotificationRuntimeState,
    clipboard: Option<&mut ClipboardBridge<P>>,
    pending_notif_payloads: &mut Vec<Vec<u8>>,
    route: &NotificationRoute<'_>,
    account_peer: DidShort,
) {
    let peer_did = account_peer.to_text();
    let identity_ok = notif_state.allows(&peer_did)
        && !mesh.notifications_denied
        && (msg.sender_device_id.is_empty() || msg.sender_device_id == peer_did)
        && (msg.target_device_id.is_empty()
            || route
                .identity_bundle
                .is_some_and(|id| id.did_short == msg.target_device_id));
    if !identity_ok {
        return;
    }
    let config = notif_state
        .profiles
        .config_for(&peer_did, &notif_state.config);
    if !notif_state.profiles.permits(&peer_did, &msg.package_name)
        || !is_package_allowed(&msg.package_name, &mesh.subscription.packages, &config)
    {
        let pkg = msg.package_name.trim();
        println!(
            "<= notifi_trans dropped unlisted package (has_package={})",
            !pkg.is_empty()
        );
        if (!mesh.subscription.packages.is_empty() || !config.include_recent_apps)
            && is_valid_package_name(pkg)
            && mesh.reactive_unsub_sent.len() < MAX_REACTIVE_UNSUB
            && mesh.reactive_unsub_sent.insert(pkg.to_owned())
        {
            pending_notif_payloads.push(encode_unsubscribe_request(&[pkg.to_owned()]));
            println!(
                "-> mesh 00150323 queued reactive notifi_trans un_sub on {}",
                route.peer_did
            );
        }
        return;
    }
    if notif_state.dedup.accept(&msg, crate::now_millis()) {
        let verify_code = notif_state
            .config
            .auto_copy_verify_code
            .then(|| msg.extract_verify_code())
            .flatten();
        let verify_code_copied = verify_code.as_deref().zip(clipboard).map(|(code, bridge)| {
            // Ok(false) means the code is already on the clipboard.
            bridge.apply_local_text_without_echo(code).is_ok()
        });
        let Some(cb) = route.on_event else {
            println!(
                "<= phone notification received (content hidden, has_verify_code={})",
                verify_code.is_some()
            );
            return;
        };
        println!(
            "<= notifi_trans accepted (has_package={}, has_verify_code={})",
            !msg.package_name.is_empty(),
            verify_code.is_some()
        );
        let app_name = config.display_name_for(&msg.package_name);
        cb(crate::NativeEvent::PhoneNotificationReceived {
            peer_did,
            peer_addr: route.peer_addr.to_owned(),
            device_name: msg.device_name,
            package_name: msg.package_name,
            app_name,
            notification_id: msg.notification_id,
            notification_key: msg.notification_key,
            category: msg.category,
            title: msg.title,
            content: msg.content,
            timestamp: msg.timestamp,
            verify_code,
            verify_code_copied,
        });
    }
}

fn handle_notification_query(
    mesh: &mut MeshChannel,
    code: i32,
    packages: &[String],
    notif_state: &NotificationRuntimeState,
    pending_notif_payloads: &mut Vec<Vec<u8>>,
    peer_did: &str,
) {
    println!(
        "<= notifi_trans query_callback from {peer_did}: code={code} ({} apps)",
        packages.len()
    );
    if code == CODE_SUCCESS {
        let desired = if mesh.subscription.packages.is_empty() {
            notif_state
                .profiles
                .config_for(peer_did, &notif_state.config)
                .enabled_packages()
        } else {
            mesh.subscription.packages.clone()
        };
        let stale = stale_subscribed_packages(packages, &desired);
        if !stale.is_empty() {
            println!(
                "-> mesh 00150323 unsubscribing {} stale notification app(s) on {peer_did}",
                stale.len()
            );
            for batch in stale.chunks(NOTIFICATION_BATCH) {
                pending_notif_payloads.push(encode_unsubscribe_request(batch));
            }
        }
    }
}

impl ChannelSocket {
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn poll<P: Pasteboard>(
        &mut self,
        link_remote: SocketAddr,
        allowed_peer: IpAddr,
        peer_did: &str,
        now: u32,
        trust_state: &mut TrustRuntimeState,
        mut clipboard: Option<&mut ClipboardBridge<P>>,
        on_event: Option<&dyn Fn(crate::NativeEvent)>,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let mut activity = false;

        // 1. Send deferred Express TlvHandshake once the peer has installed SocketPacket.
        if let Some(peer) = self.remote
            && let Some(due) = self.pending_handshake_at
            && Instant::now() >= due
        {
            self.pending_handshake_at = None;
            let trans_key = generate_transfer_key()?;
            let server = ExpressDataServer::start("0.0.0.0:0", &trans_key, self.inbox_dir.clone())?;
            let data_port = server.port();
            let handshake =
                ExpressHandshake::server(data_port, trans_key, EXPRESS_DATA_CONNECTIONS);
            self.send_express_frame(peer, now, &handshake.encode())?;
            println!(
                "-> express handshake (TCP data port {data_port}, {EXPRESS_DATA_CONNECTIONS} connections)"
            );
            self.express_server = Some(server);
            activity = true;
        }

        // 2. Drain completed/failed TCP file streams and emit StreamRcvEnd.
        if let Some(peer) = self.remote {
            let mut events = Vec::new();
            if let Some(server) = &self.express_server {
                while let Some(event) = server.try_recv_event() {
                    events.push(event);
                }
            }
            for event in events {
                activity = true;
                match event {
                    StreamEvent::Progress {
                        stream_id,
                        filename,
                        received_bytes,
                        total_bytes,
                        bytes_per_sec,
                    } => {
                        if let Some(cb) = on_event {
                            cb(crate::NativeEvent::FileTransferProgress {
                                transfer_id: format!("rx-{stream_id}"),
                                direction: "receive".to_owned(),
                                filename,
                                transferred_bytes: received_bytes,
                                total_bytes,
                                bytes_per_sec,
                            });
                        }
                    }
                    StreamEvent::Completed {
                        stream_id,
                        path,
                        bytes,
                        sha256,
                        reused,
                    } => {
                        let manifest_index = self
                            .active_transfer_streams
                            .remove(&stream_id)
                            .flatten()
                            .or_else(|| {
                                self.completed_transfer_streams
                                    .get(&stream_id)
                                    .copied()
                                    .flatten()
                            });
                        self.completed_transfer_streams
                            .insert(stream_id, manifest_index);
                        let duplicate = manifest_index.is_some_and(|index| {
                            self.transfer_manifest.as_mut().is_some_and(|manifest| {
                                let was_saved = manifest.saved[index];
                                manifest.saved[index] = true;
                                was_saved
                            })
                        });
                        if reused {
                            println!("<= already saved {}", path.display());
                        } else if duplicate {
                            match std::fs::remove_file(&path) {
                                Ok(()) => println!(
                                    "<= discarded duplicate retry {} for manifest entry {}",
                                    path.display(),
                                    manifest_index.unwrap_or_default()
                                ),
                                Err(error) => eprintln!(
                                    "<- failed to discard duplicate retry {}: {error}",
                                    path.display()
                                ),
                            }
                        } else {
                            println!(
                                "<= saved {} ({bytes} bytes, sha256 {})",
                                path.display(),
                                hex_digest(&sha256)
                            );
                        }
                        if let Some(index) = manifest_index {
                            let superseded: Vec<i32> = self
                                .active_transfer_streams
                                .iter()
                                .filter_map(|(&other_stream, other_index)| {
                                    (*other_index == Some(index)).then_some(other_stream)
                                })
                                .collect();
                            for other_stream in superseded {
                                self.active_transfer_streams.remove(&other_stream);
                                self.completed_transfer_streams
                                    .insert(other_stream, Some(index));
                                if let Some(server) = &self.express_server {
                                    let _ = server.cancel_receive(other_stream);
                                }
                                self.send_stream_rcv_end(peer, now, other_stream, 1)?;
                                println!(
                                    "-> superseded retry stream {other_stream} with saved manifest entry {index}"
                                );
                            }
                        }
                        self.send_stream_rcv_end(peer, now, stream_id, 1)?;
                        if !duplicate && !reused {
                            self.received_files.push(ReceivedFile {
                                stream_id,
                                path,
                                bytes,
                                sha256,
                            });
                        }
                    }
                    StreamEvent::Failed { stream_id, error } => {
                        self.active_transfer_streams.remove(&stream_id);
                        eprintln!("<- express stream {stream_id} failed: {error}");
                        if let Some(cb) = on_event {
                            cb(crate::NativeEvent::FileReceiveFailed { stream_id, error });
                        }
                        self.send_stream_rcv_end(peer, now, stream_id, -1)?;
                    }
                }
            }
            // Flush KCP timers/retransmissions on every tick.
            send(&self.socket, peer, self.endpoint.flush_datagrams(now)?)?;
        }

        // 2. Drain all queued secondary UDP datagrams.
        let mut buffer = [0; 4096];
        loop {
            let (len, peer) = match self.socket.recv_from(&mut buffer) {
                Ok(packet) => packet,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error.into()),
            };
            if peer.ip() != allowed_peer || self.remote.is_some_and(|remote| peer != remote) {
                continue;
            }
            if self.remote.is_none() {
                let Ok((segment, _)) = Segment::parse(&buffer[..len]) else {
                    continue;
                };
                if segment.conv != CONV || segment.command != Command::Push || segment.sequence != 0
                {
                    continue;
                }
                println!("<- phone started KCP on the negotiated UDP port");
                self.remote = Some(peer);
            }
            activity = true;
            let messages = self.endpoint.receive(&buffer[..len], now)?;
            send(&self.socket, peer, self.endpoint.flush_datagrams(now)?)?;
            for message in messages {
                self.handle_channel_message(
                    link_remote,
                    peer,
                    peer_did,
                    now,
                    &message.bytes,
                    trust_state,
                    clipboard.as_deref_mut(),
                    on_event,
                )?;
            }
        }
        Ok(activity)
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn handle_channel_message<P: Pasteboard>(
        &mut self,
        link_remote: SocketAddr,
        peer: SocketAddr,
        peer_did: &str,
        now: u32,
        bytes: &[u8],
        trust_state: &mut TrustRuntimeState,
        clipboard: Option<&mut ClipboardBridge<P>>,
        on_event: Option<&dyn Fn(crate::NativeEvent)>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if !self.negotiated
            && let Some(negotiation) = SocketNegotiation::decode(bytes)
            && negotiation.target_channel == PROBE_CHANNEL_ID
        {
            self.negotiated = true;
            self.peer_mtu = usize::try_from(negotiation.mtu)
                .unwrap_or(65_280)
                .clamp(1024, 65_000);
            println!(
                "<- channel {} negotiation, MTU {}, synchronous send {}",
                negotiation.target_channel, negotiation.mtu, negotiation.sync_send
            );
            let reply = SocketNegotiationResponse {
                channel_id: PROBE_CHANNEL_ID,
                mtu: DEFAULT_CHANNEL_MTU,
            }
            .encode();
            send(
                &self.socket,
                peer,
                self.endpoint.send_datagrams(&reply, now)?,
            )?;
            println!("-> channel negotiation response ({} bytes)", reply.len());

            if self.file_policy.accepts_express_handshake()
                && self.service_kind == ServiceKind::FileTransfer
            {
                // Give the peer's callback thread a brief window to install SetSocketPacket
                // before sending the first encrypted 81 04 Express handshake.
                self.pending_handshake_at = Some(Instant::now() + Duration::from_millis(60));
            }
            return Ok(());
        }

        // SocketPacket::Unpack / FragmentUtils::Assemble uses a single transport_key layer:
        // 81 04 for single-frame messages, 82 58 / 82 78 for fragmented messages.
        let channel_bytes = if bytes.get(..2) == Some(&[0x81, 0x04]) {
            match socket_crypto::open(&self.transport_key, bytes) {
                Ok(plaintext) => plaintext,
                Err(error) => {
                    eprintln!("<- failed to open 81 04 socket packet: {error}");
                    return Ok(());
                }
            }
        } else {
            let fragment = match socket_crypto::open_channel_fragment(&self.transport_key, bytes) {
                Ok(fragment) => fragment,
                Err(error) => {
                    let header = bytes.get(..4);
                    eprintln!(
                        "<- channel message, {} bytes, header {header:02x?}: {error}",
                        bytes.len()
                    );
                    return Ok(());
                }
            };
            let Some(assembled) = self.reassembler.push(fragment)? else {
                return Ok(());
            };
            assembled
        };
        let Some(payload) = ChannelPayload::decode(&channel_bytes) else {
            eprintln!(
                "<- unrecognized channel payload ({} bytes)",
                channel_bytes.len()
            );
            return Ok(());
        };
        match payload {
            ChannelPayload::Bytes(express_bytes) => {
                if self.service_kind == ServiceKind::TrustService {
                    self.handle_trust_payload(
                        link_remote,
                        peer,
                        peer_did,
                        now,
                        &express_bytes,
                        trust_state,
                        on_event,
                    )?;
                } else if self.service_kind == ServiceKind::CameraP2p {
                    // Phone uses `com.milink.service:cameraP2P` as an auxiliary peer-ready
                    // channel before starting the WFD RTSP video stream.
                } else if self.service_kind == ServiceKind::DistributedHardware {
                    if self.hardware_inbox.len() < 64 {
                        self.hardware_inbox.push_back(express_bytes);
                    }
                } else {
                    self.handle_express_control(peer, peer_did, now, &express_bytes, on_event)?;
                }
            }
            ChannelPayload::StreamEvent {
                send_id,
                event_type,
                meta,
            } => {
                if self.service_kind == ServiceKind::Synergy {
                    self.handle_synergy_stream_event(peer, now, send_id, event_type, meta)?;
                }
            }
            ChannelPayload::StreamData {
                send_id,
                offset,
                length,
                payload,
            } => {
                if self.service_kind == ServiceKind::Synergy {
                    self.handle_synergy_stream_data(peer, now, send_id, offset, length, &payload)?;
                }
            }
            ChannelPayload::Message {
                payload,
                message_type,
            } => {
                if self.service_kind == ServiceKind::TrustService {
                    self.handle_trust_payload(
                        link_remote,
                        peer,
                        peer_did,
                        now,
                        &payload,
                        trust_state,
                        on_event,
                    )?;
                } else if self.service_kind == ServiceKind::CameraP2p {
                    // Auxiliary cameraP2P message; media flows over WFD RTSP.
                } else if self.service_kind == ServiceKind::DistributedHardware {
                    if self.hardware_inbox.len() < 64 {
                        self.hardware_inbox.push_back(payload);
                    }
                } else if message_type == CLIP_MESSAGE_TYPE
                    && let Some(bridge) = clipboard
                {
                    match ClipPacket::decode(&payload) {
                        Ok(packet) => apply_incoming_clipboard(bridge, &packet, on_event),
                        Err(error) => {
                            eprintln!("<- invalid ClipPacket ({} bytes): {error}", payload.len());
                        }
                    }
                } else {
                    println!(
                        "<- channel message type={message_type}, {} bytes",
                        payload.len()
                    );
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_trust_payload(
        &mut self,
        link_remote: SocketAddr,
        peer: SocketAddr,
        peer_did: &str,
        now: u32,
        bytes: &[u8],
        trust_state: &mut TrustRuntimeState,
        on_event: Option<&dyn Fn(crate::NativeEvent)>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let Some(ts) = self.trust_session.as_mut() else {
            return Ok(());
        };
        let Ok(raw_text) = std::str::from_utf8(bytes) else {
            return Ok(());
        };
        let text = raw_text.trim_end_matches('\0');
        let channel_port = self.socket.local_addr().map_or(0, |a| a.port());
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text)
            && let Some(ev) = parsed.get("event_name").and_then(serde_json::Value::as_i64)
        {
            let ov = parsed
                .get("override_event_name")
                .and_then(serde_json::Value::as_i64);
            let keys: Vec<&str> = parsed
                .as_object()
                .map_or_default(|m| m.keys().map(String::as_str).collect());
            if let Some(err) = parsed.get("error_code").and_then(serde_json::Value::as_i64) {
                println!(
                    "<- MiTrustService event={ev} override={ov:?} error_code={err} keys={keys:?}"
                );
            } else {
                println!("<- MiTrustService event={ev} override={ov:?} keys={keys:?}");
            }
        }
        match ts.handle_incoming_json(text) {
            Ok(TrustStep::Reply { replies }) => {
                for reply in replies {
                    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&reply)
                        && let Some(ev) =
                            parsed.get("event_name").and_then(serde_json::Value::as_i64)
                    {
                        println!("-> MiTrustService reply event={ev}");
                    }
                    self.send_express_frame(peer, now, reply.as_bytes())?;
                }
                send(&self.socket, peer, self.endpoint.flush_datagrams(now)?)?;
            }
            Ok(TrustStep::NeedBind { .. }) => {
                let request_id =
                    trust_state.alloc_request(link_remote, channel_port, PendingTrustKind::Bind);
                println!("-> MiTrustService queued TrustAuthRequest id={request_id} op=bind");
                if let Some(cb) = on_event {
                    cb(crate::NativeEvent::TrustAuthRequest {
                        request_id,
                        operation: "bind".to_owned(),
                        peer_did: peer_did.to_owned(),
                        payload_hex: String::new(),
                    });
                }
            }
            Ok(TrustStep::NeedTouchIdSign {
                immediate_replies,
                prefix_bytes,
            }) => {
                for reply in immediate_replies {
                    self.send_express_frame(peer, now, reply.as_bytes())?;
                }
                send(&self.socket, peer, self.endpoint.flush_datagrams(now)?)?;
                let request_id =
                    trust_state.alloc_request(link_remote, channel_port, PendingTrustKind::Auth);
                println!("-> MiTrustService queued TrustAuthRequest id={request_id} op=auth");
                if let Some(cb) = on_event {
                    cb(crate::NativeEvent::TrustAuthRequest {
                        request_id,
                        operation: "auth".to_owned(),
                        peer_did: peer_did.to_owned(),
                        payload_hex: bytes_to_hex_lower(&prefix_bytes),
                    });
                }
            }
            Ok(TrustStep::Cancelled) => {
                trust_state.pending.retain(|_, p| {
                    !(p.link_remote == link_remote && p.channel_port == channel_port)
                });
            }
            Err(err) => {
                eprintln!("<- MiTrustService payload error: {err}");
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn handle_express_control(
        &mut self,
        peer: SocketAddr,
        peer_did: &str,
        now: u32,
        bytes: &[u8],
        on_event: Option<&dyn Fn(crate::NativeEvent)>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let frame = match ExpressFrame::decode(bytes) {
            Ok(frame) => frame,
            Err(error) => {
                eprintln!("<- invalid express control frame: {error}");
                return Ok(());
            }
        };
        match frame.selector {
            SELECTOR_BYTE_STREAM => {
                let chunk = ByteStreamChunk::decode(frame)?;
                if let Some((sn, assembled)) = self.byte_stream.push(&chunk)? {
                    self.handle_file_protocol(peer, peer_did, now, sn, &assembled, on_event)?;
                }
            }
            SELECTOR_STREAM_SND => {
                let send = StreamSend::decode(frame)?;
                if self.pending_file_offer.is_some()
                    || matches!(
                        self.file_policy,
                        IncomingFilePolicy::Reject | IncomingFilePolicy::Disabled
                    )
                    || (self.file_policy == IncomingFilePolicy::RequireApproval
                        && self
                            .transfer_manifest
                            .as_ref()
                            .and_then(|m| m.match_stream(&send))
                            .is_none())
                {
                    self.send_stream_rcv_end(peer, now, send.stream_id, -1)?;
                    return Ok(());
                }
                let filename = if send.filename.is_empty() {
                    send.mime_type.as_str()
                } else {
                    send.filename.as_str()
                };
                println!(
                    "<- express stream {} ({:?}, {} bytes, mime {:?})",
                    send.stream_id, filename, send.content_length, send.mime_type
                );
                if self
                    .completed_transfer_streams
                    .contains_key(&send.stream_id)
                {
                    println!(
                        "<- duplicate completed express stream {}; re-acknowledging",
                        send.stream_id
                    );
                    self.send_stream_rcv_end(peer, now, send.stream_id, 1)?;
                    return Ok(());
                }
                let manifest_index = match self.transfer_manifest.as_ref() {
                    None => None,
                    Some(manifest) => match manifest.match_stream(&send) {
                        None => {
                            eprintln!(
                                "<- express stream {} metadata differs from the accepted manifest; continuing",
                                send.stream_id
                            );
                            None
                        }
                        Some(index) if manifest.saved[index] => {
                            // A sender retry after a lost StreamRcvEnd still
                            // expects the normal Begin -> data -> End exchange.
                            // Receive it through the normal path and discard
                            // the duplicate once its bytes are complete.
                            println!(
                                "<- retry express stream {} for already-saved manifest entry {index}; receiving duplicate",
                                send.stream_id
                            );
                            Some(index)
                        }
                        Some(index) => Some(index),
                    },
                };
                if let Some(&active_index) = self.active_transfer_streams.get(&send.stream_id) {
                    if let (Some(active_index), Some(index)) = (active_index, manifest_index)
                        && active_index != index
                    {
                        eprintln!(
                            "<- express stream {} reused for a different manifest entry",
                            send.stream_id
                        );
                        self.send_stream_rcv_end(peer, now, send.stream_id, -1)?;
                        return Ok(());
                    }
                    // Duplicate announcement of the stream we are already
                    // receiving: repeat RcvBegin idempotently.
                    self.send_stream_rcv_begin(peer, now, send.stream_id, 2)?;
                    return Ok(());
                }
                if let Some(server) = &self.express_server {
                    let expected_bytes = u64::try_from(send.content_length).unwrap_or(0);
                    if let Err(error) =
                        server.start_receive_with_size(send.stream_id, filename, expected_bytes)
                    {
                        eprintln!(
                            "<- failed to start express receive stream {}: {error}",
                            send.stream_id
                        );
                        if let Some(cb) = on_event {
                            cb(crate::NativeEvent::FileReceiveFailed {
                                stream_id: send.stream_id,
                                error: error.to_string(),
                            });
                        }
                        self.send_stream_rcv_end(peer, now, send.stream_id, -1)?;
                        return Ok(());
                    }
                    self.active_transfer_streams
                        .insert(send.stream_id, manifest_index);
                    self.send_stream_rcv_begin(peer, now, send.stream_id, 2)?;
                }
            }
            other => {
                println!(
                    "<- express control selector {other} ({} bytes)",
                    bytes.len()
                );
            }
        }
        Ok(())
    }

    fn handle_synergy_stream_event(
        &mut self,
        peer: SocketAddr,
        now: u32,
        send_id: i32,
        event_type: StreamEventType,
        meta: Option<StreamSendMeta>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        match event_type {
            StreamEventType::StreamSend => {
                let Some(meta) = meta else {
                    self.send_synergy_stream_event(peer, now, send_id, StreamEventType::Failed)?;
                    return Ok(());
                };
                if meta.total_length < 0 {
                    self.send_synergy_stream_event(peer, now, send_id, StreamEventType::Failed)?;
                    return Ok(());
                }
                let session_id = parse_synergy_session_id(&meta.tag);
                let filename = sanitize_synergy_filename(&meta.file_name);
                if let Err(err) = std::fs::create_dir_all(&self.inbox_dir) {
                    eprintln!("<- synergy failed to create inbox dir: {err}");
                    self.send_synergy_stream_event(peer, now, send_id, StreamEventType::Failed)?;
                    return Ok(());
                }
                let temp_path = self.inbox_dir.join(format!(".{filename}.{send_id}.part"));
                match File::create(&temp_path) {
                    Ok(file) => {
                        println!(
                            "<- synergy inbound StreamSend id={send_id} ({filename:?}, {} bytes, session={session_id})",
                            meta.total_length
                        );
                        self.synergy_incoming.insert(
                            send_id,
                            SynergyIncomingStream {
                                session_id,
                                filename,
                                total_length: meta.total_length,
                                received: 0,
                                temp_path,
                                file,
                            },
                        );
                        self.send_synergy_stream_event(
                            peer,
                            now,
                            send_id,
                            StreamEventType::Accepted,
                        )?;
                    }
                    Err(err) => {
                        eprintln!("<- synergy failed to create staging file: {err}");
                        self.send_synergy_stream_event(
                            peer,
                            now,
                            send_id,
                            StreamEventType::Failed,
                        )?;
                    }
                }
            }
            StreamEventType::Cancel | StreamEventType::Failed => {
                if let Some(stream) = self.synergy_incoming.remove(&send_id) {
                    let _ = std::fs::remove_file(&stream.temp_path);
                    println!(
                        "<- synergy inbound stream {send_id} aborted ({event_type:?}, {:?})",
                        stream.filename
                    );
                }
            }
            StreamEventType::Accepted | StreamEventType::Succeeded => {}
        }
        Ok(())
    }

    fn handle_synergy_stream_data(
        &mut self,
        peer: SocketAddr,
        now: u32,
        send_id: i32,
        offset: i64,
        length: i32,
        payload: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        if offset < 0 {
            if let Some(stream) = self.synergy_incoming.remove(&send_id) {
                let _ = std::fs::remove_file(&stream.temp_path);
            }
            return Ok(());
        }
        if length == 0 {
            let Some(mut stream) = self.synergy_incoming.remove(&send_id) else {
                return Ok(());
            };
            if offset != stream.total_length || stream.received != stream.total_length {
                let _ = std::fs::remove_file(&stream.temp_path);
                eprintln!(
                    "<- synergy inbound stream {send_id} size mismatch (offset={offset}, received={}, expected={})",
                    stream.received, stream.total_length
                );
                self.send_synergy_stream_event(peer, now, send_id, StreamEventType::Failed)?;
                return Ok(());
            }
            if let Err(err) = stream.file.flush() {
                let _ = std::fs::remove_file(&stream.temp_path);
                eprintln!("<- synergy inbound stream {send_id} flush failed: {err}");
                self.send_synergy_stream_event(peer, now, send_id, StreamEventType::Failed)?;
                return Ok(());
            }
            drop(stream.file);
            match publish_staged_file(&stream.temp_path, &self.inbox_dir, &stream.filename) {
                Ok(final_path) => {
                    let bytes = u64::try_from(stream.received).unwrap_or(0);
                    println!(
                        "<= synergy inbound received {} ({bytes} bytes, session={})",
                        final_path.display(),
                        stream.session_id
                    );
                    self.send_synergy_stream_event(peer, now, send_id, StreamEventType::Succeeded)?;
                    self.synergy_events.push_back(SynergyEvent::FileReceived {
                        session_id: stream.session_id,
                        filename: stream.filename,
                        path: final_path,
                        bytes,
                    });
                }
                Err(err) => {
                    let _ = std::fs::remove_file(&stream.temp_path);
                    eprintln!("<- synergy inbound publish failed: {err}");
                    self.send_synergy_stream_event(peer, now, send_id, StreamEventType::Failed)?;
                }
            }
            return Ok(());
        }

        let Some(stream) = self.synergy_incoming.get_mut(&send_id) else {
            return Ok(());
        };
        let chunk_len = usize::try_from(length).unwrap_or(usize::MAX);
        if offset != stream.received
            || chunk_len != payload.len()
            || stream.received.saturating_add(i64::from(length)) > stream.total_length
        {
            if let Some(removed) = self.synergy_incoming.remove(&send_id) {
                let _ = std::fs::remove_file(&removed.temp_path);
            }
            self.send_synergy_stream_event(peer, now, send_id, StreamEventType::Failed)?;
            return Ok(());
        }
        if let Err(err) = stream.file.write_all(payload) {
            eprintln!("<- synergy inbound write failed: {err}");
            if let Some(removed) = self.synergy_incoming.remove(&send_id) {
                let _ = std::fs::remove_file(&removed.temp_path);
            }
            self.send_synergy_stream_event(peer, now, send_id, StreamEventType::Failed)?;
            return Ok(());
        }
        stream.received += i64::from(length);
        Ok(())
    }

    fn send_synergy_stream_event(
        &mut self,
        peer: SocketAddr,
        now: u32,
        send_id: i32,
        event_type: StreamEventType,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let cf = ChannelPayload::StreamEvent {
            send_id,
            event_type,
            meta: None,
        }
        .encode();
        self.send_channel_frame(peer, now, &cf)
    }

    fn accept_file_request(
        &mut self,
        peer: SocketAddr,
        now: u32,
        request: &FileSendRequest,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // Remember the accepted manifest. Later StreamSnd frames are matched
        // against it so a retried announcement of an already-saved file is
        // acknowledged, not published again as `filename (1)`.
        let same_task = !request.task_id.is_empty()
            && self
                .transfer_manifest
                .as_ref()
                .is_some_and(|manifest| manifest.task_id == request.task_id);
        if !same_task {
            self.active_transfer_streams.clear();
            self.completed_transfer_streams.clear();
            self.transfer_manifest = Some(IncomingTransfer::new(
                request.task_id.clone(),
                request.files.clone(),
            ));
        }
        println!("-> accepting file offer (version {})", request.version);
        let reply =
            FileSendRequestResponse::accept_with_task(request.version, request.task_id.clone())
                .encode_envelope();
        self.send_file_protocol_response(peer, now, &reply)
    }

    fn respond_pending_file_offer(
        &mut self,
        now: u32,
        accept: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let Some(pending) = self.pending_file_offer.take() else {
            return Ok(());
        };
        if accept {
            self.accept_file_request(pending.peer, now, &pending.request)
        } else {
            println!(
                "-> rejecting file offer {} (declined by user)",
                pending.offer_id
            );
            let reply =
                FileSendRequestResponse::reject(pending.request.version, 1).encode_envelope();
            self.send_file_protocol_response(pending.peer, now, &reply)
        }
    }

    fn set_require_approval(&mut self, require: bool) {
        if matches!(
            self.file_policy,
            IncomingFilePolicy::AutoAccept | IncomingFilePolicy::RequireApproval
        ) {
            self.file_policy = if require {
                IncomingFilePolicy::RequireApproval
            } else {
                IncomingFilePolicy::AutoAccept
            };
        }
    }

    fn handle_file_send_request(
        &mut self,
        peer: SocketAddr,
        peer_did: &str,
        now: u32,
        request: FileSendRequest,
        on_event: Option<&dyn Fn(crate::NativeEvent)>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let names: Vec<String> = request
            .files
            .iter()
            .map(|file| format!("{} ({} B)", file.name, file.size))
            .collect();
        println!(
            "<- file offer from {:?} (task {}): {}",
            request.device_name,
            request.task_id,
            names.join(", ")
        );
        if let Some(pending) = &self.pending_file_offer {
            if pending.request.task_id != request.task_id {
                let reply = FileSendRequestResponse::reject(request.version, 1).encode_envelope();
                self.send_file_protocol_response(peer, now, &reply)?;
            }
            return Ok(());
        }
        if self.file_policy == IncomingFilePolicy::RequireApproval
            && let Some(cb) = on_event
        {
            let offer_id = NEXT_FILE_OFFER_ID.fetch_add(1, Ordering::Relaxed);
            let file_count = request.files.len().max(1);
            let total_bytes: u64 = request
                .files
                .iter()
                .fold(0_u64, |acc, f| acc.saturating_add(f.size));
            let first_name = request
                .files
                .first()
                .map(|f| f.name.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("文件");
            let summary = if request.files.len() > 1 {
                format!("{first_name} 等 {} 个文件", request.files.len())
            } else {
                first_name.to_owned()
            };
            let sender_name = request.device_name.trim().to_owned();
            self.pending_file_offer = Some(PendingFileOffer {
                offer_id,
                peer,
                request,
            });
            cb(crate::NativeEvent::FileTransferApprovalRequested {
                offer_id,
                peer_did: peer_did.to_owned(),
                sender_name,
                file_count,
                total_bytes,
                summary,
            });
            return Ok(());
        }
        if self.file_policy == IncomingFilePolicy::AutoAccept {
            self.accept_file_request(peer, now, &request)?;
        } else {
            println!("-> rejecting file offer (auto_accept disabled)");
            let reply = FileSendRequestResponse::reject(request.version, 1).encode_envelope();
            self.send_file_protocol_response(peer, now, &reply)?;
        }
        Ok(())
    }

    fn handle_file_protocol(
        &mut self,
        peer: SocketAddr,
        peer_did: &str,
        now: u32,
        _sn: i32,
        bytes: &[u8],
        on_event: Option<&dyn Fn(crate::NativeEvent)>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let protocol = match FileSendProtocol::decode(bytes) {
            Ok(protocol) => protocol,
            Err(error) => {
                eprintln!(
                    "<- invalid FileSendProtocol ({} bytes): {error}",
                    bytes.len()
                );
                return Ok(());
            }
        };
        match protocol.msg_type {
            TYPE_SEND_REQUEST => {
                let request = FileSendRequest::decode(&protocol.data)?;
                self.handle_file_send_request(peer, peer_did, now, request, on_event)?;
            }
            TYPE_SEND_COMPLETE => {
                let complete = FileSendComplete::decode(&protocol.data)?;
                println!(
                    "<- file transfer complete (task {}, version {})",
                    complete.task_id, complete.version
                );
                let reply = FileSendComplete {
                    version: complete.version,
                    task_id: String::new(),
                }
                .encode_response();
                self.send_file_protocol_response(peer, now, &reply)?;
                if self.file_policy == IncomingFilePolicy::RequireApproval {
                    self.transfer_manifest = None;
                }
                self.completed_tasks += 1;
            }
            TYPE_SEND_REQUEST_RESPONSE => {
                let response = FileSendRequestResponse::decode(&protocol.data)?;
                println!(
                    "<- file request response (version {}, reject {})",
                    response.version, response.reject_reason
                );
            }
            TYPE_SEND_COMPLETE_RESPONSE => {
                let response = FileSendComplete::decode(&protocol.data)?;
                println!("<- file complete response (version {})", response.version);
            }
            kind => {
                println!(
                    "<- FileSendProtocol kind={kind}, {} bytes",
                    protocol.data.len()
                );
            }
        }
        Ok(())
    }

    fn send_file_protocol_response(
        &mut self,
        peer: SocketAddr,
        now: u32,
        reply: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let sn = self.next_control_serial();
        println!(
            "-> express byte response serial {sn} ({} bytes)",
            reply.len()
        );
        for chunk_frame in ByteStreamChunk::encode_all(sn, reply) {
            self.send_express_frame(peer, now, &chunk_frame)?;
        }
        Ok(())
    }

    fn next_control_serial(&mut self) -> i32 {
        let serial = self.next_control_serial;
        self.next_control_serial = self.next_control_serial.wrapping_add(1);
        serial
    }

    fn send_stream_rcv_begin(
        &mut self,
        peer: SocketAddr,
        now: u32,
        stream_id: i32,
        mode: i32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let begin = StreamRcvBegin {
            serial: self.next_control_serial(),
            stream_id,
            mode,
        };
        println!(
            "-> stream receive begin serial {}, stream {}, mode {}",
            begin.serial, begin.stream_id, begin.mode
        );
        self.send_express_frame(peer, now, &begin.encode())
    }

    fn send_stream_rcv_end(
        &mut self,
        peer: SocketAddr,
        now: u32,
        stream_id: i32,
        result: i32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let end = StreamRcvEnd {
            serial: self.next_control_serial(),
            stream_id,
            result,
        };
        println!(
            "-> stream receive end serial {}, stream {}, result {}",
            end.serial, end.stream_id, end.result
        );
        self.send_express_frame(peer, now, &end.encode())
    }

    fn send_channel_frame(
        &mut self,
        peer: SocketAddr,
        now: u32,
        channel_frame: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        // Single-layer SocketPacket framing (matches SocketPacket::Pack + FragmentUtils::Assemble):
        // use 81 04 when the ChannelFrame fits within peer_mtu, otherwise 82 58 fragments.
        if channel_frame.len() + 32 <= self.peer_mtu.min(usize::from(u16::MAX)) {
            let outer = socket_crypto::seal(&self.transport_key, channel_frame)?;
            send(
                &self.socket,
                peer,
                self.endpoint.send_datagrams(&outer, now)?,
            )?;
        } else {
            let fragments = socket_crypto::seal_channel_fragments(
                &self.transport_key,
                channel_frame,
                self.peer_mtu,
            )?;
            for fragment in fragments {
                send(
                    &self.socket,
                    peer,
                    self.endpoint.send_datagrams(&fragment, now)?,
                )?;
            }
        }
        Ok(())
    }

    fn send_clip_packet(
        &mut self,
        peer: SocketAddr,
        now: u32,
        packet: &ClipPacket,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let channel_frame = ChannelPayload::Message {
            payload: packet.encode(),
            message_type: CLIP_MESSAGE_TYPE,
        }
        .encode();
        self.send_channel_frame(peer, now, &channel_frame)
    }

    fn send_express_frame(
        &mut self,
        peer: SocketAddr,
        now: u32,
        express_bytes: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let channel_frame = ChannelPayload::Bytes(express_bytes.to_vec()).encode();
        self.send_channel_frame(peer, now, &channel_frame)
    }
}

enum OfferStage {
    Idle,
    WaitingStatus {
        transaction: u64,
        local_seq: u64,
        peer_seq: u8,
        service: ServiceKind,
    },
    WaitingAccountFinished {
        transaction: u64,
        local_seq: u64,
        peer_seq: u8,
        service: ServiceKind,
        responder: Box<AccountPairResponder>,
    },
    WaitingKey {
        transaction: u64,
        local_seq: u64,
        peer_seq: u8,
        service: ServiceKind,
    },
    Protected {
        account_peer: Option<DidShort>,
        transaction: u64,
        local_seq: u64,
        peer_seq: u8,
        service: ServiceKind,
        key: Box<RecordKey>,
        response_sent: bool,
        port_request: Option<PortRequest>,
    },
}

impl Link {
    fn alloc_local_seq(&mut self) -> u64 {
        let seq = self.next_local_seq.max(1);
        self.next_local_seq = if seq >= 254 { 1 } else { seq + 1 };
        seq
    }
    fn send_notification_topic(
        &mut self,
        socket: &UdpSocket,
        now: u32,
        source: DidShort,
        extend: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let Some(mesh) = &mut self.mesh else {
            return Ok(());
        };
        if !mesh.synced {
            return Ok(());
        }
        let target = mesh.account_peer.ok_or("missing account peer")?;
        let payload = mc_proto::message_center::encode_addressed_topic(
            TOPIC_NOTIFI_TRANS,
            mesh.mc_seq,
            &[0],
            extend,
            Some((source, target)),
        );
        mesh.mc_seq = mesh.mc_seq.wrapping_add(1) & 0x0f;
        let mut body = vec![mesh.peer_seq, 1];
        body.extend_from_slice(&mesh.key.seal(&payload)?);
        let packet = Envelope::new(KIND_ENCRYPTED, body).to_vec();
        send(
            socket,
            self.remote,
            self.endpoint.send_datagrams(&packet, now)?,
        )?;
        Ok(())
    }

    fn send_mesh_offline_notify(
        &mut self,
        socket: &UdpSocket,
        now: u32,
        local_name: &str,
        bundle: &IdentityCertBundle,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let Some(mesh) = &mut self.mesh else {
            return Ok(());
        };
        let offline = super::native_send::build_mesh_offline_notify_frame(local_name, bundle);
        let mut off_body = vec![mesh.peer_seq, 1];
        off_body.extend_from_slice(&mesh.key.seal(&offline)?);
        let off_packet = Envelope::new(KIND_ENCRYPTED, off_body).to_vec();
        send(
            socket,
            self.remote,
            self.endpoint.send_datagrams(&off_packet, now)?,
        )?;
        Ok(())
    }

    fn send_mesh_sync_update(
        &mut self,
        socket: &UdpSocket,
        now: u32,
        local_name: &str,
        bundle: &IdentityCertBundle,
        notification_sync: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.send_mesh_offline_notify(socket, now, local_name, bundle)?;
        if let Some(mesh) = &mut self.mesh {
            // Give HyperOS DevRepo ~80 ms to process DEVICE_OFFLINE before the
            // new SyncFrame arrives; a back-to-back pair can be ignored.
            mesh.pending_sync = Some(PendingMeshSync {
                due: Instant::now() + MESH_OFFLINE_SYNC_DELAY,
                notification_sync,
                emit_synced: false,
            });
        }
        Ok(())
    }

    fn flush_pending_mesh_sync(
        &mut self,
        socket: &UdpSocket,
        now: u32,
        local_name: &str,
        identity_bundle: Option<&IdentityCertBundle>,
        notif_state: &mut NotificationRuntimeState,
        on_event: Option<&dyn Fn(crate::NativeEvent)>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let due_sync = self
            .mesh
            .as_ref()
            .and_then(|mesh| mesh.pending_sync.as_ref())
            .is_some_and(|pending| Instant::now() >= pending.due);
        if !due_sync {
            return Ok(());
        }
        let Some(mesh) = self.mesh.as_mut() else {
            return Ok(());
        };
        let Some(pending) = mesh.pending_sync.take() else {
            return Ok(());
        };
        if let Some(bundle) = identity_bundle {
            let sync = super::native_send::build_mesh_sync_frame_with_options(
                local_name,
                bundle,
                pending.notification_sync,
            );
            let packet = crate::mesh_initiator::sync_frame_packet(mesh.peer_seq, &mesh.key, &sync)?;
            send(
                socket,
                self.remote,
                self.endpoint.send_datagrams(&packet, now)?,
            )?;
            println!(
                "-> mesh 00150323 sent SyncFrame to peer_seq={} (notification_sync={}, {} bytes plaintext)",
                mesh.peer_seq,
                pending.notification_sync,
                sync.len()
            );
        }
        if pending.emit_synced {
            mesh.synced = true;
            if let Some(cb) = on_event {
                cb(crate::NativeEvent::MeshSynced {
                    peer_did: self.peer_did.clone(),
                });
            }
            if notif_state.allows(&self.peer_did) {
                notif_state.schedule_subscribe(NOTIFY_INITIAL_SUBSCRIBE_DELAY);
            }
        }
        Ok(())
    }

    fn broadcast_clip_packet(
        &mut self,
        socket: &UdpSocket,
        now: u32,
        pkt: &ClipPacket,
        on_event: Option<&dyn Fn(crate::NativeEvent)>,
    ) {
        let preview = clipboard_packet_preview(pkt);
        if let Some(mesh) = &mut self.mesh
            && mesh.synced
            && let Ok(msg) = BroadcastMessage::decode(&pkt.base, &pkt.extend)
        {
            // Match the phone's UniClip wire shape: the MessageCenter topic
            // item sequence is the same 7-bit sequence already encoded in
            // `base[0] >> 1`, not the unrelated notification mesh counter.
            let payload = encode_message_center_clipboard(msg.version & 0x0f, &msg);
            let mut body = vec![mesh.peer_seq, 1];
            match mesh.key.seal(&payload) {
                Ok(sealed) => {
                    body.extend_from_slice(&sealed);
                    let packet = Envelope::new(KIND_ENCRYPTED, body).to_vec();
                    match self.endpoint.send_datagrams(&packet, now) {
                        Ok(dgrams) => match send(socket, self.remote, dgrams) {
                            Ok(()) => {
                                if let Some(cb) = on_event {
                                    cb(crate::NativeEvent::ClipboardSent {
                                        sequence: pkt.sequence,
                                        channel: "mesh".to_owned(),
                                        preview: preview.clone(),
                                    });
                                }
                            }
                            Err(error) => {
                                emit_diagnostic(
                                    on_event,
                                    format!("-> failed to push mesh clipboard update: {error}"),
                                );
                            }
                        },
                        Err(error) => {
                            emit_diagnostic(
                                on_event,
                                format!("-> failed to segment mesh clipboard update: {error}"),
                            );
                        }
                    }
                }
                Err(error) => {
                    emit_diagnostic(
                        on_event,
                        format!("-> failed to seal mesh clipboard update: {error}"),
                    );
                }
            }
        }
        for ch in &mut self.channel_sockets {
            if ch.service_kind == ServiceKind::Clipboard
                && ch.negotiated
                && let Some(peer) = ch.remote
            {
                match ch.send_clip_packet(peer, now, pkt) {
                    Ok(()) => {
                        if let Some(cb) = on_event {
                            cb(crate::NativeEvent::ClipboardSent {
                                sequence: pkt.sequence,
                                channel: "channel".to_owned(),
                                preview: preview.clone(),
                            });
                        }
                    }
                    Err(error) => {
                        emit_diagnostic(
                            on_event,
                            format!("-> failed to push local clipboard update: {error}"),
                        );
                    }
                }
            }
        }
    }

    fn advance_outbound_mesh(
        &mut self,
        ctx: &InboundContext<'_>,
        frame: &Announcement,
        notif_state: &mut NotificationRuntimeState,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let InboundContext {
            socket,
            now,
            identity_bundle,
            ..
        } = *ctx;
        let accepted = self.outbound_mesh.as_ref().is_some_and(
            |stage| matches!(stage, OutboundMeshStage::Handshake(h) if h.accepts(frame)),
        );
        if !accepted {
            return Ok(false);
        }
        let step = match self.outbound_mesh.as_mut() {
            Some(OutboundMeshStage::Handshake(handshake)) => {
                handshake.advance(frame, identity_bundle)?
            }
            _ => return Ok(false),
        };
        match step {
            MeshInitiatorStep::Pending => {}
            MeshInitiatorStep::Reply(bytes) => {
                send(
                    socket,
                    self.remote,
                    self.endpoint.send_datagrams(&bytes, now)?,
                )?;
            }
            MeshInitiatorStep::Rejected { code, stage } => {
                let error = match stage {
                    AccountPairRejectStage::ServerNotify => {
                        format!("peer rejected 00150323 account pair status {code}")
                    }
                    AccountPairRejectStage::ServerFinished => {
                        format!("peer rejected ClientFinished with alert status {code}")
                    }
                };
                return Err(error.into());
            }
            MeshInitiatorStep::Connected {
                key,
                peer_seq,
                tx,
                local_seq,
            } => {
                self.finish_outbound_mesh_connected(
                    ctx,
                    (tx, local_seq, peer_seq),
                    key,
                    notif_state,
                )?;
            }
        }
        Ok(true)
    }

    fn finish_outbound_mesh_connected(
        &mut self,
        ctx: &InboundContext<'_>,
        ids: (u64, u64, u8),
        key: Box<RecordKey>,
        notif_state: &mut NotificationRuntimeState,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let InboundContext {
            socket,
            now,
            local_name,
            identity_bundle,
            on_event,
            ..
        } = *ctx;
        let (tx, local_seq, peer_seq) = ids;
        let ack = crate::mesh_initiator::connection_ack(tx, local_seq, peer_seq, &key)?;
        send(
            socket,
            self.remote,
            self.endpoint.send_datagrams(&ack, now)?,
        )?;
        let mut pending_sync = None;
        let mut synced = true;
        if let Some(bundle) = identity_bundle {
            if super::native_send::device_type_reset_needed() {
                // Clear a stale cached type (TYPE_PAD or older OtherPc)
                // and give HyperOS DevRepo ~80 ms to commit the offline
                // transition before SyncFrame arrives; a back-to-back
                // pair can be ignored, leaving the peer thinking this
                // computer is offline.
                let offline =
                    super::native_send::build_mesh_offline_notify_frame(local_name, bundle);
                let packet = crate::mesh_initiator::sync_frame_packet(peer_seq, &key, &offline)?;
                send(
                    socket,
                    self.remote,
                    self.endpoint.send_datagrams(&packet, now)?,
                )?;
                synced = false;
                pending_sync = Some(PendingMeshSync {
                    due: Instant::now() + MESH_OFFLINE_SYNC_DELAY,
                    notification_sync: notif_state.allows(&self.peer_did),
                    emit_synced: true,
                });
            } else {
                let sync = super::native_send::build_mesh_sync_frame_with_options(
                    local_name,
                    bundle,
                    notif_state.allows(&self.peer_did),
                );
                let packet = crate::mesh_initiator::sync_frame_packet(peer_seq, &key, &sync)?;
                send(
                    socket,
                    self.remote,
                    self.endpoint.send_datagrams(&packet, now)?,
                )?;
                println!(
                    "-> mesh 00150323 sent SyncFrame to peer_seq={peer_seq} (notification_sync={}, {} bytes plaintext)",
                    notif_state.allows(&self.peer_did),
                    sync.len()
                );
            }
        }
        self.mesh = Some(MeshChannel {
            app_query: None,
            subscription: Subscription::default(),
            notifications_denied: false,
            reactive_unsub_sent: HashSet::new(),
            tx,
            local_seq,
            peer_seq,
            mc_seq: 1,
            key,
            account_peer: DidShort::parse(&self.peer_did).ok(),
            synced,
            pending_sync,
        });
        self.outbound_mesh = None;
        if synced {
            if let Some(cb) = on_event {
                cb(crate::NativeEvent::MeshSynced {
                    peer_did: self.peer_did.clone(),
                });
            }
            if notif_state.allows(&self.peer_did) {
                notif_state.schedule_subscribe(NOTIFY_INITIAL_SUBSCRIBE_DELAY);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn advance_outbound_synergy(
        &mut self,
        socket: &UdpSocket,
        now: u32,
        frame: &Announcement,
        identity_bundle: Option<&IdentityCertBundle>,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let current_tx = match &self.outbound_synergy {
            Some(
                OutboundSynergyStage::OfferAck { tx, .. }
                | OutboundSynergyStage::LogiResp { tx, .. },
            ) => *tx,
            Some(OutboundSynergyStage::AccountPair { flow, .. }) => flow.tx(),
            _ => return Ok(false),
        };
        if frame.sent_at != current_tx {
            return Ok(false);
        }
        if matches!(
            self.outbound_synergy,
            Some(OutboundSynergyStage::OfferAck { .. })
        ) && frame.category != 5
        {
            return Ok(false);
        }
        let stage = self.outbound_synergy.take().expect("checked Some above");
        let fail = |session_id: u64,
                    paths: &[PathBuf],
                    event_tx: &std::sync::mpsc::Sender<SynergyEvent>,
                    err: String| {
            let filename = paths
                .first()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_owned();
            eprintln!("-> synergy primary-link upload failed (session={session_id}): {err}");
            let _ = event_tx.send(SynergyEvent::SendFailed {
                session_id,
                filename,
                error: err,
            });
        };
        match stage {
            OutboundSynergyStage::OfferAck {
                tx,
                local_seq,
                session_id,
                paths,
                event_tx,
            } => {
                let Some(bundle) = identity_bundle else {
                    fail(session_id, &paths, &event_tx, "缺少同账号凭据".to_owned());
                    return Ok(true);
                };
                let peer_seq = u8::try_from(frame.sequence).unwrap_or(1);
                let (flow, notify) = AccountPairFlow::start(bundle, tx, local_seq, peer_seq)?;
                send(
                    socket,
                    self.remote,
                    self.endpoint.send_datagrams(&notify, now)?,
                )?;
                println!(
                    "-> synergy account pair client notify (session={session_id}, local_seq={local_seq}, peer_seq={peer_seq}, uid_hash {})",
                    bundle.uid_hash_hex
                );
                self.outbound_synergy = Some(OutboundSynergyStage::AccountPair {
                    flow,
                    session_id,
                    paths,
                    event_tx,
                });
            }
            OutboundSynergyStage::AccountPair {
                mut flow,
                session_id,
                paths,
                event_tx,
            } => match flow.advance(frame)? {
                AccountPairStep::Pending => {
                    self.outbound_synergy = Some(OutboundSynergyStage::AccountPair {
                        flow,
                        session_id,
                        paths,
                        event_tx,
                    });
                }
                AccountPairStep::Reply(bytes) => {
                    send(
                        socket,
                        self.remote,
                        self.endpoint.send_datagrams(&bytes, now)?,
                    )?;
                    println!("-> synergy account pair client finished (session={session_id})");
                    self.outbound_synergy = Some(OutboundSynergyStage::AccountPair {
                        flow,
                        session_id,
                        paths,
                        event_tx,
                    });
                }
                AccountPairStep::Authorized { key, peer_did } => {
                    let tx = flow.tx();
                    let local_seq = flow.local_seq();
                    let peer_seq = flow.peer_seq();
                    println!(
                        "<- synergy mutual auth succeeded (session={session_id}, peer did {peer_did})"
                    );
                    let mut transport_key_bytes = [0_u8; 32];
                    let mut channel_random = [0_u8; 32];
                    super::native_send::fill_random(&mut transport_key_bytes)?;
                    super::native_send::fill_random(&mut channel_random)?;
                    let port_request = PortRequest {
                        peer_channel: u32::try_from(local_seq).unwrap_or(2),
                        transport_key: transport_key_bytes,
                        initiator_random: channel_random.to_vec(),
                    };
                    let logi_req = ConnectionRequest {
                        service: mc_mirror::wire::SERVICE_MIRROR_SYNERGY.to_owned(),
                        private_data: port_request.to_user_info_with_system_data(
                            0,
                            USER_INFO_PLATFORM_MACOS,
                            super::native_send::USER_INFO_APP_ID,
                            &USER_INFO_SYSTEM_DATA,
                        ),
                    }
                    .encode();
                    let wrapped = announce::wrap_protected_with_seq(
                        tx,
                        &key.seal(&logi_req)?,
                        local_seq,
                        u64::from(peer_seq),
                    );
                    send(
                        socket,
                        self.remote,
                        self.endpoint.send_datagrams(&wrapped, now)?,
                    )?;
                    self.outbound_synergy = Some(OutboundSynergyStage::LogiResp {
                        tx,
                        local_seq,
                        peer_seq,
                        session_id,
                        paths,
                        event_tx,
                        key,
                        transport_key_bytes,
                    });
                }
                AccountPairStep::Rejected { code, stage } => {
                    let message = match stage {
                        AccountPairRejectStage::ServerNotify => {
                            format!("协同通道账号互认被拒 (status {code})")
                        }
                        AccountPairRejectStage::ServerFinished => {
                            format!("协同通道互认完成阶段被拒 (status {code})")
                        }
                    };
                    fail(session_id, &paths, &event_tx, message);
                }
            },
            OutboundSynergyStage::LogiResp {
                tx,
                local_seq,
                peer_seq,
                session_id,
                paths,
                event_tx,
                key,
                transport_key_bytes,
            } => {
                if let Some(body) = frame.protected_body.as_deref()
                    && let Ok(plain) = key.open(body)
                    && let Ok((status, _)) = logical::connection_response_status(&plain)
                {
                    if status != 0 {
                        fail(
                            session_id,
                            &paths,
                            &event_tx,
                            format!("手机拒绝协同通道连接 (status {status})"),
                        );
                        return Ok(true);
                    }
                    let ack = crate::mesh_initiator::connection_ack(tx, local_seq, peer_seq, &key)?;
                    send(
                        socket,
                        self.remote,
                        self.endpoint.send_datagrams(&ack, now)?,
                    )?;
                    println!(
                        "<- synergy logical response accepted on primary link (session={session_id}); awaiting PortResponse"
                    );
                    self.outbound_synergy = Some(OutboundSynergyStage::PortResp {
                        session_id,
                        paths,
                        event_tx,
                        key,
                        transport_key_bytes,
                    });
                } else {
                    self.outbound_synergy = Some(OutboundSynergyStage::LogiResp {
                        tx,
                        local_seq,
                        peer_seq,
                        session_id,
                        paths,
                        event_tx,
                        key,
                        transport_key_bytes,
                    });
                }
            }
            other @ OutboundSynergyStage::PortResp { .. } => {
                self.outbound_synergy = Some(other);
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn try_handle_outbound_synergy_port_response(&mut self, message_bytes: &[u8]) -> bool {
        let Some(OutboundSynergyStage::PortResp { key, .. }) = &self.outbound_synergy else {
            return false;
        };
        let Ok((env, _)) = Envelope::parse(message_bytes) else {
            return false;
        };
        let Ok(payload) = super::native_send::decode_kind41_payload(key, &env.body) else {
            return false;
        };
        let Ok(port_response) = mc_proto::channel::PortResponse::decode(&payload) else {
            return false;
        };
        let Some(OutboundSynergyStage::PortResp {
            session_id,
            paths,
            event_tx,
            transport_key_bytes,
            ..
        }) = self.outbound_synergy.take()
        else {
            return false;
        };
        let peer_ip = self.remote.ip();
        println!(
            "<- synergy negotiated channel {} on UDP {} (session={session_id}); starting Express upload",
            port_response.local_channel, port_response.local_port
        );
        let _ = std::thread::Builder::new()
            .name(format!("mcl-synergy-data-{session_id}"))
            .spawn(move || {
                super::native_send::stream_synergy_files_on_channel(
                    peer_ip,
                    port_response.local_port,
                    port_response.local_channel,
                    transport_key_bytes,
                    session_id,
                    &paths,
                    |ev| {
                        let _ = event_tx.send(ev);
                    },
                );
            });
        true
    }

    fn handle_message<P: Pasteboard>(
        &mut self,
        message: &Message,
        ctx: &InboundContext<'_>,
        notif_state: &mut NotificationRuntimeState,
        clipboard: Option<&mut ClipboardBridge<P>>,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let InboundContext { socket, now, .. } = *ctx;
        if matches!(self.outbound_mesh, Some(OutboundMeshStage::Hello))
            && let Ok(peer_hello) = Hello::parse(&message.bytes)
            && peer_hello.role == 2
            && peer_hello.body_field == 4
        {
            return self.handle_outbound_hello(ctx, &peer_hello);
        }
        if let Some(keepalive) = message.keepalive_body() {
            if let Some(counter) = keepalive_request_counter(&keepalive) {
                let own = self.endpoint.take_counter();
                let reply = Endpoint::keepalive_envelope(&Endpoint::build_pong_v5(own, counter));
                send(
                    socket,
                    self.remote,
                    self.endpoint.send_datagrams(&reply, now)?,
                )?;
            }
        } else if message.kind == Some(announce::KIND) {
            self.handle_announcement(message, ctx, notif_state)?;
            return Ok(true);
        } else if message.kind == Some(KIND_ENCRYPTED) {
            return self.handle_encrypted_message(message, ctx, notif_state, clipboard);
        } else {
            println!(
                "<- link message kind={:?}, {} bytes",
                message.kind,
                message.bytes.len()
            );
        }
        Ok(false)
    }

    fn handle_encrypted_message<P: Pasteboard>(
        &mut self,
        message: &Message,
        ctx: &InboundContext<'_>,
        notif_state: &mut NotificationRuntimeState,
        clipboard: Option<&mut ClipboardBridge<P>>,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        if self.try_handle_outbound_synergy_port_response(&message.bytes) {
            return Ok(true);
        }
        let decoded = self.mesh.as_ref().and_then(|mesh| {
            let (env, _) = Envelope::parse(&message.bytes).ok()?;
            super::native_send::decode_kind41_payload(&mesh.key, &env.body).ok()
        });
        let Some(plain) = decoded else {
            println!(
                "<- kind 41 encrypted control, {} bytes",
                message.bytes.len()
            );
            return Ok(false);
        };
        let module_id = plain.first().copied().unwrap_or(0xff);
        if module_id == MODULE_ID_MESSAGE_CENTER {
            match decode_topics(&plain) {
                Ok(items) => {
                    self.handle_message_center(items, ctx, notif_state, clipboard);
                }
                Err(error) => {
                    emit_diagnostic(
                        ctx.on_event,
                        format!("<- mesh 00150323 MessageCenter decode error: {error}"),
                    );
                }
            }
        } else if module_id == 0 {
            self.handle_mesh_sync(&plain, ctx, notif_state)?;
        }
        Ok(false)
    }

    fn handle_message_center<P: Pasteboard>(
        &mut self,
        items: Vec<mc_proto::message_center::TopicItem>,
        ctx: &InboundContext<'_>,
        notif_state: &mut NotificationRuntimeState,
        clipboard: Option<&mut ClipboardBridge<P>>,
    ) {
        let InboundContext {
            socket,
            now,
            identity_bundle,
            on_event,
            ..
        } = *ctx;
        let mut clipboard_ref = clipboard;
        let mut pending_notif_payloads: Vec<Vec<u8>> = Vec::new();
        for item in items {
            if item.static_topic_id == Some(STATIC_TOPIC_ID_CLIPBOARD)
                || item.topic_name == CLIPBOARD_TOPIC_NAME
            {
                let clip = match BroadcastMessage::decode(&item.base, &item.extend) {
                    Ok(clip) => clip,
                    Err(error) => {
                        emit_diagnostic(
                            on_event,
                            format!(
                                "<- clipboard broadcast decode failed from {} (seq={}, base={}B, extend={}B): {error}",
                                self.peer_did,
                                item.seq,
                                item.base.len(),
                                item.extend.len()
                            ),
                        );
                        continue;
                    }
                };
                if let Some(bridge) = clipboard_ref.as_deref_mut() {
                    let (base, extend) = clip.encode();
                    let pkt = ClipPacket {
                        sequence: u64::from(item.seq),
                        source_did: self.peer_did.clone(),
                        base,
                        extend,
                        full_text: None,
                    };
                    apply_incoming_clipboard(bridge, &pkt, on_event);
                }
            } else if notif_state.allows(&self.peer_did)
                && self
                    .mesh
                    .as_ref()
                    .is_some_and(|mesh| mesh.synced && mesh.account_peer.is_some())
                && item.topic_name == TOPIC_NOTIFI_TRANS
            {
                self.handle_notification_message(
                    &item.extend,
                    notif_state,
                    clipboard_ref.as_deref_mut(),
                    identity_bundle,
                    on_event,
                    &mut pending_notif_payloads,
                );
            }
        }
        if !pending_notif_payloads.is_empty()
            && let Some(local_did) = identity_bundle.and_then(|b| b.parsed_did_short().ok())
        {
            for payload in pending_notif_payloads {
                if let Err(err) = self.send_notification_topic(socket, now, local_did, &payload) {
                    eprintln!("-> mesh 00150323 send notifi_trans follow-up failed: {err}");
                }
            }
        }
    }

    fn handle_notification_message<P: Pasteboard>(
        &mut self,
        extend: &[u8],
        notif_state: &mut NotificationRuntimeState,
        clipboard: Option<&mut ClipboardBridge<P>>,
        identity_bundle: Option<&IdentityCertBundle>,
        on_event: Option<&dyn Fn(crate::NativeEvent)>,
        pending_notif_payloads: &mut Vec<Vec<u8>>,
    ) {
        let peer_did = self.peer_did.clone();
        let peer_addr = self.remote.to_string();
        let Some(mesh) = self.mesh.as_mut() else {
            return;
        };
        let Some(account_peer) = mesh.account_peer else {
            return;
        };
        match decode_notif_trans(extend) {
            Ok(InboundNotifTrans::Notification(msg)) => {
                let route = NotificationRoute {
                    peer_did: &peer_did,
                    peer_addr: &peer_addr,
                    identity_bundle,
                    on_event,
                };
                handle_phone_notification(
                    mesh,
                    *msg,
                    notif_state,
                    clipboard,
                    pending_notif_payloads,
                    &route,
                    account_peer,
                );
            }
            Ok(InboundNotifTrans::SubscribeCallback { code, results }) => {
                let Some(next) = mesh.subscription.acknowledge(code, &results) else {
                    return;
                };
                if matches!(next, NotificationSyncState::Subscribing) {
                    notif_state.schedule_subscribe(Duration::from_millis(100));
                } else if matches!(next, NotificationSyncState::Active { .. })
                    && !mesh.subscription.query_sent
                {
                    mesh.subscription.query_sent = true;
                    pending_notif_payloads.push(encode_query_request());
                    println!(
                        "-> mesh 00150323 queued notifi_trans query for reconciliation on {peer_did}"
                    );
                }
                println!("<= notifi_trans sub_callback from {peer_did}: code={code} -> {next:?}");
                mesh.notifications_denied = !matches!(
                    next,
                    NotificationSyncState::Active { .. } | NotificationSyncState::Subscribing
                );
                mesh.subscription.terminal = matches!(
                    next,
                    NotificationSyncState::Active { .. }
                        | NotificationSyncState::SwitchOff
                        | NotificationSyncState::Error { .. }
                        | NotificationSyncState::Disabled
                );
                notif_state.state = next;
                // Leave other peers' pending subscriptions scheduled.
                if matches!(
                    notif_state.state,
                    NotificationSyncState::AwaitingPhonePermission
                ) && notif_state.retry_attempts < NOTIFY_MAX_RETRIES
                {
                    notif_state.next_subscribe_at = Some(Instant::now() + NOTIFY_RETRY_INTERVAL);
                }
                notif_state.emit_state(&peer_did, on_event);
            }
            Ok(InboundNotifTrans::UnsubscribeCallback { code, .. }) => {
                println!("<= notifi_trans un_sub_callback from {peer_did}: code={code}");
            }
            Ok(InboundNotifTrans::QueryCallback { code, packages }) => {
                handle_notification_query(
                    mesh,
                    code,
                    &packages,
                    notif_state,
                    pending_notif_payloads,
                    &peer_did,
                );
            }
            Ok(InboundNotifTrans::Unknown {
                class_name,
                method_name,
            }) => {
                println!("<- notifi_trans unknown {class_name}.{method_name}");
            }
            Err(err) => {
                eprintln!("<- notifi_trans JSON decode error: {err}");
            }
        }
    }

    fn handle_mesh_sync(
        &mut self,
        plain: &[u8],
        ctx: &InboundContext<'_>,
        notif_state: &mut NotificationRuntimeState,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let InboundContext {
            socket,
            now,
            local_name,
            identity_bundle,
            on_event,
            ..
        } = *ctx;
        let Some(mesh) = self.mesh.as_mut() else {
            return Ok(());
        };
        let Ok(outer) = mc_proto::pb::decode(&plain[1..]) else {
            return Ok(());
        };
        let sync_type = mc_proto::pb::varint(&outer, 1);
        if sync_type == Some(1)
            && let Some(bundle) = identity_bundle
        {
            let reply = super::native_send::build_mesh_reply_sync_frame_with_options(
                local_name,
                bundle,
                notif_state.allows(&self.peer_did) && mesh.account_peer.is_some(),
            );
            let mut body = vec![mesh.peer_seq, 1];
            body.extend_from_slice(&mesh.key.seal(&reply)?);
            let packet = Envelope::new(KIND_ENCRYPTED, body).to_vec();
            send(
                socket,
                self.remote,
                self.endpoint.send_datagrams(&packet, now)?,
            )?;
            mesh.synced = true;
            if let Some(cb) = on_event {
                cb(crate::NativeEvent::MeshSynced {
                    peer_did: self.peer_did.clone(),
                });
            }
            if notif_state.allows(&self.peer_did) && !mesh.subscription.terminal {
                notif_state.schedule_subscribe(NOTIFY_INITIAL_SUBSCRIBE_DELAY);
            }
            println!(
                "-> mesh 00150323 sent ReplySyncFrame to peer_seq={} (notification_sync={})",
                mesh.peer_seq,
                notif_state.allows(&self.peer_did)
            );
        } else if sync_type == Some(2) {
            println!(
                "<- mesh 00150323 received ReplySyncFrame ({} bytes plaintext)",
                plain.len()
            );
            if notif_state.allows(&self.peer_did) && !mesh.subscription.terminal {
                notif_state.schedule_subscribe(Duration::from_millis(100));
            }
        }
        Ok(())
    }

    fn handle_logical_disconnect(&mut self, frame: &Announcement) {
        // HyperOS uses LOGI_CONN_DISCONNECT to tear down a single logical
        // connection without closing KCP. Only clear the 00150323 Mesh when
        // the disconnect targets the Mesh's transaction or sequence ids;
        // disconnecting a sibling file-transfer or hardware channel on the
        // same primary must leave a healthy clipboard Mesh untouched.
        let mesh_matches = self.mesh.as_ref().is_some_and(|mesh| {
            disconnect_matches(frame, mesh.tx, mesh.local_seq, u64::from(mesh.peer_seq))
        });
        let had_mesh = mesh_matches && self.mesh.take().is_some();
        let offer_matches = match &self.offer {
            OfferStage::WaitingStatus {
                transaction,
                local_seq,
                peer_seq,
                service: ServiceKind::Mesh,
            }
            | OfferStage::WaitingAccountFinished {
                transaction,
                local_seq,
                peer_seq,
                service: ServiceKind::Mesh,
                ..
            }
            | OfferStage::WaitingKey {
                transaction,
                local_seq,
                peer_seq,
                service: ServiceKind::Mesh,
            }
            | OfferStage::Protected {
                transaction,
                local_seq,
                peer_seq,
                service: ServiceKind::Mesh,
                ..
            } => disconnect_matches(frame, *transaction, *local_seq, u64::from(*peer_seq)),
            _ => false,
        };
        if offer_matches {
            self.offer = OfferStage::Idle;
        }
        let handshake_matches = match &self.outbound_mesh {
            Some(OutboundMeshStage::Handshake(h)) => {
                disconnect_matches(frame, h.tx(), h.local_seq(), 0)
            }
            Some(OutboundMeshStage::Hello) => {
                frame.sent_at == 0 && frame.sequence == 0 && frame.dest_sequence == 0
            }
            None => false,
        };
        let had_handshake = handshake_matches && self.outbound_mesh.take().is_some();
        if had_mesh || offer_matches || had_handshake {
            self.mesh_disconnected = true;
            if self.channel_sockets.is_empty() && matches!(self.offer, OfferStage::Idle) {
                self.keepalive_enabled = false;
            }
            println!(
                "<- kind 17 category=4 (LOGI_CONN_DISCONNECT, reason={:?}): cleared 00150323 mesh on {}",
                frame.close_reason, self.remote
            );
        } else {
            println!(
                "<- kind 17 category=4 (LOGI_CONN_DISCONNECT, seq={}, dest={}, reason={:?}): ignored non-mesh disconnect on {}",
                frame.sequence, frame.dest_sequence, frame.close_reason, self.remote
            );
        }
    }

    fn handle_announcement(
        &mut self,
        message: &Message,
        ctx: &InboundContext<'_>,
        notif_state: &mut NotificationRuntimeState,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let InboundContext {
            socket,
            now,
            offer_mode,
            inbox_dir,
            synergy_staging_dir,
            auto_accept,
            identity_bundle,
            trust_state,
            on_event,
            ..
        } = *ctx;
        let Ok(frame) = Announcement::parse(&message.bytes) else {
            println!("<- kind 17 control, {} bytes", message.bytes.len());
            return Ok(());
        };
        if frame.category == 4 {
            self.handle_logical_disconnect(&frame);
            return Ok(());
        }
        match self.advance_outbound_mesh(ctx, &frame, notif_state) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(error) => {
                eprintln!("<- outbound mesh 00150323 error: {error}");
                if let Some(cb) = on_event {
                    cb(crate::NativeEvent::ClipboardFailed {
                        error: error.to_string(),
                    });
                }
                return Ok(());
            }
        }
        if self.advance_outbound_synergy(socket, now, &frame, identity_bundle)? {
            return Ok(());
        }
        if let Some(body) = &frame.protected_body {
            println!("<- kind 17 protected body, {} bytes", body.len());
        } else if frame.category == 5 && !frame.services.is_empty() {
            let meta: Vec<(u64, u64, usize)> = frame
                .services
                .iter()
                .map(|s| (s.medium, s.capability, s.cache.len()))
                .collect();
            println!(
                "<- kind 17 category={} seq={} services={:?} meta={meta:?}",
                frame.category,
                frame.sequence,
                frame.names()
            );
        } else {
            println!(
                "<- kind 17 category={} services={:?}",
                frame.category,
                frame.names()
            );
        }
        if offer_mode != OfferMode::Observe {
            self.advance_offer(
                socket,
                now,
                &frame,
                offer_mode,
                inbox_dir,
                synergy_staging_dir,
                auto_accept,
                identity_bundle,
                trust_state,
            )?;
        }
        Ok(())
    }

    fn handle_outbound_hello(
        &mut self,
        ctx: &InboundContext<'_>,
        peer_hello: &Hello,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let InboundContext {
            socket,
            now,
            identity_bundle,
            on_event,
            ..
        } = *ctx;
        self.outbound_mesh = None;
        let Some(bundle) = identity_bundle else {
            return Ok(false);
        };
        if !peer_hello
            .device
            .account_hash
            .eq_ignore_ascii_case(&bundle.uid_hash_hex)
        {
            if let Some(cb) = on_event {
                cb(crate::NativeEvent::ClipboardFailed {
                    error: "对端账号哈希与本地登录凭据不一致，无法建立同账号剪贴板通道".to_owned(),
                });
            }
            return Ok(false);
        }
        self.peer_did.clone_from(&peer_hello.device.device_id);
        if let Some(cb) = on_event {
            cb(crate::NativeEvent::PeerConnected {
                peer_did: self.peer_did.clone(),
                peer_addr: self.remote.to_string(),
                same_account: true,
                device_type: u8::try_from(peer_hello.device.device_type)
                    .ok()
                    .filter(|&dt| dt != 0),
            });
        }
        let tx = super::native_send::random_tx_id()?;
        let local_seq = self.alloc_local_seq();
        let (handshake, offer) = MeshInitiator::start(bundle, tx, local_seq);
        send(
            socket,
            self.remote,
            self.endpoint.send_datagrams(&offer, now)?,
        )?;
        self.outbound_mesh = Some(OutboundMeshStage::Handshake(handshake));
        Ok(true)
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn advance_offer(
        &mut self,
        socket: &UdpSocket,
        now: u32,
        frame: &Announcement,
        mode: OfferMode,
        inbox_dir: &Path,
        synergy_staging_dir: Option<&Path>,
        auto_accept: bool,
        identity_bundle: Option<&IdentityCertBundle>,
        trust_state: &TrustRuntimeState,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let transaction = frame.sent_at;
        let current = std::mem::replace(&mut self.offer, OfferStage::Idle);
        let (next, label, reply) = match (current, frame.file_auth_request, &frame.account_pair) {
            (_, _, _) if let Some(service) = offered_service(frame) => {
                let local_seq = self.alloc_local_seq();
                let peer_seq = u8::try_from(frame.sequence).unwrap_or(1);
                let uid_feature = identity_bundle
                    .filter(|b| self.peer_account_hash.eq_ignore_ascii_case(&b.uid_hash_hex))
                    .map(|b| mc_identity::account_pair::build_uid_feature(&b.user_id));
                let trust_level = if uid_feature.is_some() {
                    announce::TRUST_LEVEL_SAME_ACCOUNT
                } else {
                    announce::TRUST_LEVEL_EVERY_ONE
                };
                (
                    OfferStage::WaitingStatus {
                        transaction,
                        local_seq,
                        peer_seq,
                        service,
                    },
                    "offer acknowledgement",
                    announce::build_offer_ack_with_seq(
                        transaction,
                        trust_level,
                        uid_feature.as_deref(),
                        local_seq,
                        u64::from(peer_seq),
                    ),
                )
            }
            (
                OfferStage::WaitingStatus {
                    transaction: expected,
                    local_seq,
                    peer_seq,
                    service,
                },
                _,
                Some(AccountPairMessage::ClientNotify(client_km)),
            ) if expected == transaction
                && frame.category == 6
                && let Some(bundle) = identity_bundle =>
            {
                match AccountPairResponder::respond_client_notify(bundle, client_km) {
                    Ok((responder, server_km, encrypted_cred)) => (
                        OfferStage::WaitingAccountFinished {
                            transaction,
                            local_seq,
                            peer_seq,
                            service,
                            responder: Box::new(responder),
                        },
                        "account pair server notify",
                        announce::build_account_server_notify_with_seq(
                            &server_km.random,
                            &server_km.point,
                            &encrypted_cred,
                            transaction,
                            local_seq,
                            u64::from(peer_seq),
                        ),
                    ),
                    Err(error) => {
                        eprintln!(
                            "<- account pair notify failed ({error}); falling back to signed-out"
                        );
                        (
                            OfferStage::WaitingKey {
                                transaction,
                                local_seq,
                                peer_seq,
                                service,
                            },
                            "signed-out status",
                            announce::build_file_signed_out_response_with_seq(
                                transaction,
                                local_seq,
                                u64::from(peer_seq),
                            ),
                        )
                    }
                }
            }
            (
                OfferStage::WaitingAccountFinished {
                    transaction: expected,
                    local_seq,
                    peer_seq,
                    service,
                    responder,
                },
                _,
                Some(AccountPairMessage::ClientFinished {
                    encrypted_cred,
                    private_data,
                }),
            ) if expected == transaction && frame.category == 6 => {
                match responder.finish_client_finished(encrypted_cred) {
                    Ok((session_proof, key, peer_did)) => {
                        println!(
                            "<- same-account mutual auth succeeded (trust_level = 10, peer did {peer_did}, private_data={} B)",
                            private_data.len()
                        );
                        let finished = announce::build_account_server_finished_with_seq(
                            &session_proof,
                            transaction,
                            local_seq,
                            u64::from(peer_seq),
                        );
                        send(
                            socket,
                            self.remote,
                            self.endpoint.send_datagrams(&finished, now)?,
                        )?;
                        println!("-> account pair server finished ({} bytes)", finished.len());

                        let mut resolved_service = service;
                        let mut response_sent = false;
                        let mut port_request = None;
                        if !private_data.is_empty()
                            && matches!(mode, OfferMode::ConfirmLink | OfferMode::ReceiveFiles)
                            && let ProtectedFrame::Request(request, req_service) =
                                inspect_protected(&key, private_data, false)
                        {
                            resolved_service = req_service;
                            port_request = inspect_port_request(&request.private_data);
                            let response = key.seal(&logical::connection_response(0, &[]))?;
                            let reply = announce::wrap_protected_with_seq(
                                transaction,
                                &response,
                                local_seq,
                                u64::from(peer_seq),
                            );
                            send(
                                socket,
                                self.remote,
                                self.endpoint.send_datagrams(&reply, now)?,
                            )?;
                            response_sent = true;
                            println!(
                                "-> protected logical connection response for inline QuickConnect ({} bytes, local_seq={local_seq}, peer_seq={peer_seq})",
                                reply.len()
                            );
                            if resolved_service == ServiceKind::Mesh {
                                self.mesh = Some(MeshChannel {
                                    app_query: None,
                                    subscription: Subscription::default(),
                                    notifications_denied: false,
                                    reactive_unsub_sent: HashSet::new(),
                                    tx: transaction,
                                    local_seq,
                                    peer_seq,
                                    mc_seq: 1,
                                    key: Box::new(key),
                                    account_peer: DidShort::parse(&self.peer_did).ok(),
                                    synced: false,
                                    pending_sync: None,
                                });
                                self.offer = OfferStage::Idle;
                                return Ok(());
                            }
                        }

                        self.offer = OfferStage::Protected {
                            account_peer: DidShort::parse(&self.peer_did).ok(),
                            transaction,
                            local_seq,
                            peer_seq,
                            service: resolved_service,
                            key: Box::new(key),
                            response_sent,
                            port_request,
                        };
                        return Ok(());
                    }
                    Err(error) => {
                        eprintln!("<- account pair verification failed: {error}");
                        self.offer = OfferStage::Idle;
                        return Ok(());
                    }
                }
            }
            (
                OfferStage::WaitingStatus {
                    transaction: expected,
                    local_seq,
                    peer_seq,
                    service,
                },
                None,
                None,
            ) if expected == transaction && frame.category == 6 => (
                OfferStage::WaitingStatus {
                    transaction: expected,
                    local_seq,
                    peer_seq,
                    service,
                },
                "signed-out fallback for cached-session auth",
                announce::build_file_signed_out_response_with_seq(
                    transaction,
                    local_seq,
                    u64::from(peer_seq),
                ),
            ),
            (
                OfferStage::WaitingStatus {
                    transaction: expected,
                    local_seq,
                    peer_seq,
                    service,
                },
                Some(FileAuthRequest::Status),
                _,
            ) if expected == transaction && frame.category == 6 => (
                OfferStage::WaitingKey {
                    transaction,
                    local_seq,
                    peer_seq,
                    service,
                },
                "signed-out status",
                announce::build_file_signed_out_response_with_seq(
                    transaction,
                    local_seq,
                    u64::from(peer_seq),
                ),
            ),
            (
                OfferStage::WaitingStatus {
                    transaction: expected,
                    local_seq,
                    peer_seq,
                    service,
                }
                | OfferStage::WaitingKey {
                    transaction: expected,
                    local_seq,
                    peer_seq,
                    service,
                },
                Some(FileAuthRequest::Key(peer)),
                _,
            ) if expected == transaction && frame.category == 6 => {
                let (response, key) = match RecordKey::respond(&peer) {
                    Ok(response) => response,
                    Err(error) => {
                        eprintln!("<- ignored file key exchange: {error}");
                        self.offer = OfferStage::WaitingKey {
                            transaction: expected,
                            local_seq,
                            peer_seq,
                            service,
                        };
                        return Ok(());
                    }
                };
                (
                    OfferStage::Protected {
                        account_peer: None,
                        transaction,
                        local_seq,
                        peer_seq,
                        service,
                        key: Box::new(key),
                        response_sent: false,
                        port_request: None,
                    },
                    "fresh public key",
                    announce::build_file_key_response_with_seq(
                        &response.random,
                        &response.point,
                        transaction,
                        local_seq,
                        u64::from(peer_seq),
                    ),
                )
            }
            (
                OfferStage::Protected {
                    account_peer,
                    transaction: expected,
                    local_seq,
                    peer_seq,
                    mut service,
                    key,
                    mut response_sent,
                    mut port_request,
                },
                _,
                _,
            ) if expected == transaction => {
                let Some(body) = frame.protected_body.as_deref() else {
                    self.offer = OfferStage::Protected {
                        account_peer,
                        transaction: expected,
                        local_seq,
                        peer_seq,
                        service,
                        key,
                        response_sent,
                        port_request,
                    };
                    return Ok(());
                };
                match inspect_protected(&key, body, response_sent) {
                    ProtectedFrame::Request(request, req_service)
                        if matches!(mode, OfferMode::ConfirmLink | OfferMode::ReceiveFiles) =>
                    {
                        service = req_service;
                        port_request = inspect_port_request(&request.private_data);
                        let response = key.seal(&logical::connection_response(0, &[]))?;
                        let reply = announce::wrap_protected_with_seq(
                            transaction,
                            &response,
                            local_seq,
                            u64::from(peer_seq),
                        );
                        send(
                            socket,
                            self.remote,
                            self.endpoint.send_datagrams(&reply, now)?,
                        )?;
                        response_sent = true;
                        println!(
                            "-> protected logical connection response ({} bytes, local_seq={local_seq}, peer_seq={peer_seq})",
                            reply.len()
                        );
                        if service == ServiceKind::Mesh {
                            println!(
                                "<- mesh 00150323 logical channel ready (local_seq={local_seq}, peer_seq={peer_seq})"
                            );
                            self.mesh = Some(MeshChannel {
                                app_query: None,
                                subscription: Subscription::default(),
                                notifications_denied: false,
                                reactive_unsub_sent: HashSet::new(),
                                tx: transaction,
                                local_seq,
                                peer_seq,
                                mc_seq: 1,
                                key,
                                account_peer,
                                synced: false,
                                pending_sync: None,
                            });
                            self.offer = OfferStage::Idle;
                            return Ok(());
                        }
                    }
                    ProtectedFrame::Accepted if service == ServiceKind::Mesh => {
                        println!(
                            "<- mesh 00150323 logical channel ready (local_seq={local_seq}, peer_seq={peer_seq})"
                        );
                        self.mesh = Some(MeshChannel {
                            app_query: None,
                            subscription: Subscription::default(),
                            notifications_denied: false,
                            reactive_unsub_sent: HashSet::new(),
                            tx: transaction,
                            local_seq,
                            peer_seq,
                            mc_seq: 1,
                            key,
                            account_peer,
                            synced: false,
                            pending_sync: None,
                        });
                        self.offer = OfferStage::Idle;
                        return Ok(());
                    }
                    ProtectedFrame::Accepted if let Some(request) = port_request.take() => {
                        let channel_inbox_dir = if service == ServiceKind::Synergy {
                            synergy_staging_dir.unwrap_or(inbox_dir)
                        } else {
                            inbox_dir
                        };
                        let (mut channel_socket, reply) = open_channel_socket(
                            &key,
                            &request,
                            peer_seq,
                            service,
                            mode == OfferMode::ReceiveFiles,
                            auto_accept,
                            channel_inbox_dir.to_path_buf(),
                            trust_state,
                        )?;
                        channel_socket.logical_tx = expected;
                        channel_socket.local_seq = local_seq;
                        channel_socket.peer_seq = u64::from(peer_seq);
                        send(
                            socket,
                            self.remote,
                            self.endpoint.send_datagrams(&reply, now)?,
                        )?;
                        println!(
                            "-> protected channel response ({:?}, peer_seq={peer_seq}), listening on UDP {}",
                            channel_socket.service_kind,
                            channel_socket.socket.local_addr()?.port()
                        );
                        self.channel_sockets.push(channel_socket);
                        self.offer = OfferStage::Idle;
                        return Ok(());
                    }
                    _ => {}
                }
                self.offer = OfferStage::Protected {
                    account_peer,
                    transaction: expected,
                    local_seq,
                    peer_seq,
                    service,
                    key,
                    response_sent,
                    port_request,
                };
                return Ok(());
            }
            (other, _, _) => {
                self.offer = other;
                return Ok(());
            }
        };
        send(
            socket,
            self.remote,
            self.endpoint.send_datagrams(&reply, now)?,
        )?;
        self.offer = next;
        println!("-> {label} ({} bytes)", reply.len());
        Ok(())
    }

    fn flush(
        &mut self,
        socket: &UdpSocket,
        started: Instant,
    ) -> Result<(), Box<dyn std::error::Error>> {
        send(
            socket,
            self.remote,
            self.endpoint.flush_datagrams(super::link_tick(started))?,
        )?;
        Ok(())
    }

    fn poll_channel_socket<P: Pasteboard>(
        &mut self,
        now: u32,
        trust_state: &mut TrustRuntimeState,
        mut clipboard: Option<&mut ClipboardBridge<P>>,
        on_event: Option<&dyn Fn(crate::NativeEvent)>,
    ) -> bool {
        let mut any_active = false;
        let mut idx = 0;
        while idx < self.channel_sockets.len() {
            match self.channel_sockets[idx].poll(
                self.remote,
                self.remote.ip(),
                &self.peer_did,
                now,
                trust_state,
                clipboard.as_deref_mut(),
                on_event,
            ) {
                Ok(active) => {
                    any_active |= active;
                    idx += 1;
                }
                Err(error) => {
                    eprintln!("<- channel socket: {error}");
                    let channel = self.channel_sockets.remove(idx);
                    if let Some(cb) = on_event {
                        let error = error.to_string();
                        match channel.service_kind {
                            ServiceKind::FileTransfer => {
                                cb(crate::NativeEvent::FileReceiveFailed {
                                    stream_id: 0,
                                    error,
                                });
                            }
                            ServiceKind::Clipboard | ServiceKind::Mesh => {
                                cb(crate::NativeEvent::ClipboardFailed { error });
                            }
                            ServiceKind::TrustService
                            | ServiceKind::CameraP2p
                            | ServiceKind::DistributedHardware
                            | ServiceKind::Synergy => {}
                        }
                    }
                }
            }
        }
        any_active
    }
}

/// File offers may arrive on the most recently registered mirror link.
/// Every link receives the current policy and subsequent UI commands.
pub struct MirrorFileRouter {
    state: std::sync::Mutex<MirrorFileState>,
    emit: Box<dyn Fn(crate::NativeEvent) + Send + Sync>,
}

#[derive(Default)]
struct MirrorFileState {
    approval: bool,
    inbox: Option<PathBuf>,
    sessions: Vec<std::sync::mpsc::Sender<ServiceCommand>>,
}

impl MirrorFileRouter {
    /// Creates the shared router for one desktop client.
    pub fn new(emit: impl Fn(crate::NativeEvent) + Send + Sync + 'static) -> Self {
        Self {
            state: std::sync::Mutex::new(MirrorFileState::default()),
            emit: Box::new(emit),
        }
    }

    /// Updates current sessions and seeds sessions created after a reconnect.
    pub fn update(&self, command: &ServiceCommand) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match command {
            ServiceCommand::SetTransferApproval { require_approval } => {
                state.approval = *require_approval;
            }
            ServiceCommand::SetInboxDir(path) => state.inbox = Some(path.clone()),
            ServiceCommand::RespondFileOffer { .. } => {}
            _ => return,
        }
        state.sessions.retain(|tx| tx.send(command.clone()).is_ok());
    }

    fn subscribe(&self) -> Receiver<ServiceCommand> {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = tx.send(ServiceCommand::SetTransferApproval {
            require_approval: state.approval,
        });
        if let Some(dir) = &state.inbox {
            let _ = tx.send(ServiceCommand::SetInboxDir(dir.clone()));
        }
        state.sessions.push(tx);
        rx
    }
}

pub(crate) struct MirrorPrimaryBridge {
    file_control: Option<(std::sync::Arc<MirrorFileRouter>, Receiver<ServiceCommand>)>,
    require_approval: bool,
    socket: UdpSocket,
    session: Link,
    trust_state: TrustRuntimeState,
    started: Instant,
    local_name: String,
    pending_messages: Vec<Message>,
    drag_staging_dir: PathBuf,
    /// Whether a phone share may reuse this mirror primary link. `HyperOS`
    /// sometimes targets the most recently registered `00150323` entry, which
    /// is this link after pre-cast; rejecting that offer makes the phone stay
    /// on「等待中」even though the receiver could save the file.
    receive_file_offers: bool,
    /// Final inbox for ordinary phone shares arriving on this primary. Synergy
    /// drag-out files stay in `drag_staging_dir` until the mirror window
    /// publishes them with its drag-out feedback.
    file_inbox_dir: Option<PathBuf>,
}

impl MirrorPrimaryBridge {
    pub(crate) fn from_primary(
        mut primary: super::native_send::PrimaryClient,
        peer_hello: &Hello,
        local_name: String,
        identity: DidShort,
        user_id: String,
        rsa_pub_pkcs1: Option<Vec<u8>>,
        touch_id_available: bool,
    ) -> io::Result<Self> {
        let pending_messages = primary.take_queued();
        let started = primary.started;
        let socket = primary.socket;
        socket.set_nonblocking(true)?;
        let session = Link {
            endpoint: primary.endpoint,
            remote: primary.peer,
            peer_did: peer_hello.device.device_id.clone(),
            peer_account_hash: peer_hello.device.account_hash.clone(),
            last_seen: primary.last_rx,
            keepalive_enabled: true,
            last_ping: primary.last_ping,
            offer: OfferStage::Idle,
            outbound_mesh: None,
            outbound_synergy: None,
            // Logical connection net IDs 1..=2 may have been used by pre-cast `00150323`
            // and `com.xiaomi.mirror:cast` on this primary link.
            next_local_seq: 3,
            channel_sockets: Vec::new(),
            mesh: None,
            mesh_disconnected: false,
        };
        let mut trust_state = TrustRuntimeState::new(identity.to_text(), user_id);
        trust_state.rsa_pub_pkcs1 = rsa_pub_pkcs1;
        trust_state.touch_id_available = touch_id_available;
        let drag_staging_dir = std::env::temp_dir().join("mi-connect-lite-drag");
        Ok(Self {
            socket,
            session,
            trust_state,
            started,
            local_name,
            pending_messages,
            drag_staging_dir,
            receive_file_offers: false,
            file_control: None,
            require_approval: false,
            file_inbox_dir: None,
        })
    }

    /// Re-attaches an authenticated `00150323` Mesh key from a setup handshake to
    /// the primary that carried it, so encrypted replies on that link are not
    /// silently dropped after the transport wrapper changes.
    pub(crate) fn restore_shared_mesh(
        &mut self,
        mesh_session: Option<super::native_send::MeshSession>,
    ) {
        let Some((tx, peer_seq, key)) =
            mesh_session.and_then(super::native_send::MeshSession::into_shared_mesh)
        else {
            return;
        };
        self.session.mesh = Some(MeshChannel {
            app_query: None,
            subscription: Subscription::default(),
            notifications_denied: false,
            reactive_unsub_sent: HashSet::new(),
            account_peer: DidShort::parse(&self.session.peer_did).ok(),
            tx,
            local_seq: 1,
            peer_seq,
            mc_seq: 1,
            key,
            synced: true,
            pending_sync: None,
        });
    }

    /// Accepts phone `miLyraShareTransfer` offers arriving on the mirror primary
    /// link and publishes them straight into the normal receiver inbox.
    pub(crate) fn enable_file_receive(&mut self, inbox_dir: PathBuf) {
        let _ = std::fs::create_dir_all(&inbox_dir);
        self.file_inbox_dir = Some(inbox_dir);
        self.receive_file_offers = true;
    }

    pub(crate) fn attach_file_router(&mut self, router: std::sync::Arc<MirrorFileRouter>) {
        let rx = router.subscribe();
        self.file_control = Some((router, rx));
    }

    fn apply_file_commands(&mut self, now: u32) -> Result<(), Box<dyn std::error::Error>> {
        if let Some((_, rx)) = &self.file_control {
            for command in rx.try_iter() {
                match command {
                    ServiceCommand::SetTransferApproval { require_approval } => {
                        self.require_approval = require_approval;
                    }
                    ServiceCommand::SetInboxDir(dir) => {
                        self.file_inbox_dir = Some(dir.clone());
                        for ch in &mut self.session.channel_sockets {
                            if ch.service_kind == ServiceKind::FileTransfer {
                                ch.inbox_dir.clone_from(&dir);
                                if let Some(server) = &mut ch.express_server {
                                    server.set_inbox_dir(dir.clone());
                                }
                            }
                        }
                    }
                    ServiceCommand::RespondFileOffer { offer_id, accept } => {
                        for ch in &mut self.session.channel_sockets {
                            if ch
                                .pending_file_offer
                                .as_ref()
                                .is_some_and(|p| p.offer_id == offer_id)
                            {
                                ch.respond_pending_file_offer(now, accept)?;
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for ch in &mut self.session.channel_sockets {
            if ch.service_kind == ServiceKind::FileTransfer {
                ch.set_require_approval(self.require_approval);
            }
        }
        Ok(())
    }

    pub(crate) fn poll(
        &mut self,
        identity_bundle: Option<&IdentityCertBundle>,
        on_event: &dyn Fn(crate::NativeEvent),
    ) -> Result<(), Box<dyn std::error::Error>> {
        let router = self
            .file_control
            .as_ref()
            .map(|(router, _)| std::sync::Arc::clone(router));
        self.poll_inner::<NoopPasteboard>(identity_bundle, None, &|event| {
            if let Some(router) = &router
                && matches!(
                    &event,
                    crate::NativeEvent::FileTransferApprovalRequested { .. }
                        | crate::NativeEvent::FileTransferProgress { .. }
                        | crate::NativeEvent::FileReceiveFailed { .. }
                )
            {
                (router.emit)(event);
            } else {
                on_event(event);
            }
        })
    }

    fn poll_inner<P: Pasteboard>(
        &mut self,
        identity_bundle: Option<&IdentityCertBundle>,
        mut clipboard: Option<&mut ClipboardBridge<P>>,
        on_event: &dyn Fn(crate::NativeEvent),
    ) -> Result<(), Box<dyn std::error::Error>> {
        let now = super::link_tick(self.started);
        if self.session.last_ping.elapsed() >= Duration::from_secs(15) {
            let own = self.session.endpoint.take_counter();
            let ping = Endpoint::keepalive_envelope(&Endpoint::build_ping(own));
            send(
                &self.socket,
                self.session.remote,
                self.session.endpoint.send_datagrams(&ping, now)?,
            )?;
            self.session.last_ping = Instant::now();
        }

        let mut notif_state = NotificationRuntimeState::new(false, notification_config_path());
        let (offer_mode, auto_accept) = if self.receive_file_offers {
            (OfferMode::ReceiveFiles, true)
        } else {
            (OfferMode::ConfirmLink, false)
        };
        let inbox_dir = self
            .file_inbox_dir
            .as_deref()
            .unwrap_or(&self.drag_staging_dir);
        let ctx = InboundContext {
            socket: &self.socket,
            now,
            local_name: &self.local_name,
            offer_mode,
            inbox_dir,
            synergy_staging_dir: Some(&self.drag_staging_dir),
            auto_accept,
            identity_bundle,
            trust_state: &self.trust_state,
            on_event: Some(on_event),
        };
        for message in std::mem::take(&mut self.pending_messages) {
            self.session.last_seen = Instant::now();
            let _ = self.session.handle_message(
                &message,
                &ctx,
                &mut notif_state,
                clipboard.as_deref_mut(),
            )?;
        }

        let mut buf = [0_u8; 4096];
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((len, from)) if from == self.session.remote => {
                    self.session.last_seen = Instant::now();
                    let messages = self.session.endpoint.receive(&buf[..len], now)?;
                    let _ = self.session.flush(&self.socket, self.started);
                    for message in messages {
                        let _ = self.session.handle_message(
                            &message,
                            &ctx,
                            &mut notif_state,
                            clipboard.as_deref_mut(),
                        )?;
                    }
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error.into()),
            }
        }

        let _ = self.session.flush(&self.socket, self.started);
        self.apply_file_commands(now)?;
        if self
            .session
            .poll_channel_socket(now, &mut self.trust_state, clipboard, Some(on_event))
        {
            self.session.last_seen = Instant::now();
        }
        if self.receive_file_offers {
            for channel in &mut self.session.channel_sockets {
                for file in channel.received_files.drain(..) {
                    let filename = file
                        .path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("file")
                        .to_owned();
                    on_event(crate::NativeEvent::FileReceived {
                        stream_id: file.stream_id,
                        path: file.path.display().to_string(),
                        filename,
                        bytes: file.bytes,
                        sha256_hex: hex_digest(&file.sha256),
                    });
                }
            }
        }
        Ok(())
    }

    pub(crate) fn start_outbound_synergy(
        &mut self,
        session_id: u64,
        paths: Vec<PathBuf>,
        identity_bundle: Option<&IdentityCertBundle>,
        event_tx: std::sync::mpsc::Sender<SynergyEvent>,
    ) -> Result<(), String> {
        let now = super::link_tick(self.started);
        let uid_feature = identity_bundle
            .filter(|b| {
                self.session
                    .peer_account_hash
                    .eq_ignore_ascii_case(&b.uid_hash_hex)
            })
            .map(|b| mc_identity::account_pair::build_uid_feature(&b.user_id));
        let trust_level = if uid_feature.is_some() {
            announce::TRUST_LEVEL_SAME_ACCOUNT
        } else {
            announce::TRUST_LEVEL_EVERY_ONE
        };
        let tx = super::native_send::random_tx_id().map_err(|e| e.to_string())?;
        let local_seq = self.session.alloc_local_seq();
        let offer = announce::build_service_offer_with_seq(
            mc_mirror::wire::SERVICE_MIRROR_SYNERGY,
            trust_level,
            uid_feature.as_deref(),
            tx,
            local_seq,
        );
        send(
            &self.socket,
            self.session.remote,
            self.session
                .endpoint
                .send_datagrams(&offer, now)
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        println!(
            "-> synergy outbound offer {} on mirror primary link (session={session_id}, local_seq={local_seq}, files={}, tx={tx})",
            mc_mirror::wire::SERVICE_MIRROR_SYNERGY,
            paths.len()
        );
        self.session.outbound_synergy = Some(OutboundSynergyStage::OfferAck {
            tx,
            local_seq,
            session_id,
            paths,
            event_tx,
        });
        Ok(())
    }

    pub(crate) fn cancel_drag_session(&mut self, session_id: u64) {
        if let Some(stage) = &self.session.outbound_synergy {
            let matches = session_id == 0
                || match stage {
                    OutboundSynergyStage::OfferAck { session_id: s, .. }
                    | OutboundSynergyStage::AccountPair { session_id: s, .. }
                    | OutboundSynergyStage::LogiResp { session_id: s, .. }
                    | OutboundSynergyStage::PortResp { session_id: s, .. } => *s == session_id,
                };
            if matches {
                self.session.outbound_synergy = None;
            }
        }
    }

    pub(crate) fn drain_synergy_events(&mut self) -> Vec<SynergyEvent> {
        let mut out = Vec::new();
        for ch in &mut self.session.channel_sockets {
            if ch.service_kind == ServiceKind::Synergy {
                out.extend(ch.synergy_events.drain(..));
            }
        }
        out
    }

    pub(crate) fn has_ready_hardware_channel(&self) -> bool {
        self.session
            .channel_sockets
            .iter()
            .any(|ch| ch.service_kind == ServiceKind::DistributedHardware && ch.negotiated)
    }

    pub(crate) fn drain_hardware_payloads(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for ch in &mut self.session.channel_sockets {
            if ch.service_kind == ServiceKind::DistributedHardware {
                out.extend(ch.hardware_inbox.drain(..));
            }
        }
        out
    }

    pub(crate) fn send_disconnect(&mut self, tx: u64) -> Result<(), Box<dyn std::error::Error>> {
        let now = super::link_tick(self.started);
        let frame = mc_proto::announce::build_disconnect(tx);
        send(
            &self.socket,
            self.session.remote,
            self.session.endpoint.send_datagrams(&frame, now)?,
        )?;
        let _ = self.session.flush(&self.socket, self.started);
        Ok(())
    }

    /// Sends `00150323` `OfflineNotify` (when synced) plus `LOGI_CONN_DISCONNECT`
    /// and briefly pumps KCP so the phone releases any reverse hardware/camera
    /// channel immediately instead of holding the dead port until its ~14 s timeout.
    pub(crate) fn send_graceful_disconnect(
        &mut self,
        bundle: &IdentityCertBundle,
        tx: u64,
        local_seq: u64,
        peer_seq: u64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let now = super::link_tick(self.started);
        let inbound_channels: Vec<(u64, u64, u64)> = self
            .session
            .channel_sockets
            .iter()
            .filter(|ch| ch.logical_tx != 0)
            .map(|ch| (ch.logical_tx, ch.local_seq, ch.peer_seq))
            .collect();
        for (ch_tx, ch_local, ch_peer) in inbound_channels {
            let frame = mc_proto::announce::build_disconnect_with_seq(ch_tx, ch_local, ch_peer);
            let _ = send(
                &self.socket,
                self.session.remote,
                self.session.endpoint.send_datagrams(&frame, now)?,
            );
        }
        let mesh_ids = self
            .session
            .mesh
            .as_ref()
            .map(|m| (m.tx, m.local_seq, u64::from(m.peer_seq)));
        if self.session.mesh.is_some() {
            let _ =
                self.session
                    .send_mesh_offline_notify(&self.socket, now, &self.local_name, bundle);
        }
        if let Some((mesh_tx, mesh_local, mesh_peer)) = mesh_ids
            && mesh_tx != 0
        {
            let frame =
                mc_proto::announce::build_disconnect_with_seq(mesh_tx, mesh_local, mesh_peer);
            let _ = send(
                &self.socket,
                self.session.remote,
                self.session.endpoint.send_datagrams(&frame, now)?,
            );
        }
        let frame = mc_proto::announce::build_disconnect_with_seq(tx, local_seq, peer_seq);
        let _ = send(
            &self.socket,
            self.session.remote,
            self.session.endpoint.send_datagrams(&frame, now)?,
        );
        let deadline = Instant::now() + Duration::from_millis(60);
        let mut buf = [0_u8; 4096];
        while Instant::now() < deadline {
            let tick = super::link_tick(self.started);
            let _ = self.session.flush(&self.socket, self.started);
            match self.socket.recv_from(&mut buf) {
                Ok((len, from)) if from == self.session.remote => {
                    let _ = self.session.endpoint.receive(&buf[..len], tick);
                }
                Ok(_) => {}
                Err(err) if crate::udp_recv_error_is_benign(&err) => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        Ok(())
    }

    pub(crate) fn update_trust_capability(
        &mut self,
        rsa_pub_pkcs1_hex: Option<&str>,
        touch_id_available: bool,
    ) {
        apply_trust_capability(
            std::iter::once(&mut self.session),
            &mut self.trust_state,
            rsa_pub_pkcs1_hex,
            touch_id_available,
        );
    }

    pub(crate) fn submit_trust_response(
        &mut self,
        request_id: u64,
        ok: bool,
        data_hex: &str,
        error_code: i32,
    ) {
        let now = super::link_tick(self.started);
        let remote = self.session.remote;
        let _ = apply_submit_trust_response(
            std::iter::once((&remote, &mut self.session)),
            &mut self.trust_state,
            now,
            request_id,
            ok,
            data_hex,
            error_code,
        );
    }
}

fn emit_diagnostic(on_event: Option<&dyn Fn(crate::NativeEvent)>, message: String) {
    eprintln!("{message}");
    if let Some(cb) = on_event {
        cb(crate::NativeEvent::DiagnosticLog { message });
    }
}

pub(crate) fn truncate_preview(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    for _ in 0..max_chars {
        let Some(ch) = chars.next() else {
            return out;
        };
        out.push(ch);
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Character budget of the clipboard text previews carried by
/// [`crate::NativeEvent::ClipboardReceived`] and
/// [`crate::NativeEvent::ClipboardSent`].
pub(crate) const CLIPBOARD_PREVIEW_CHARS: usize = 120;

/// Treat transport receipt and a successful OS write as separate outcomes.
pub(crate) fn apply_incoming_clipboard<P: Pasteboard>(
    bridge: &mut ClipboardBridge<P>,
    packet: &ClipPacket,
    on_event: Option<&dyn Fn(crate::NativeEvent)>,
) {
    match bridge.apply_remote_packet(packet) {
        Ok(Some(text)) => {
            println!(
                "<= clipboard synced from {} ({} chars)",
                packet.source_did,
                text.chars().count()
            );
            if let Some(cb) = on_event {
                cb(crate::NativeEvent::ClipboardReceived {
                    source_did: packet.source_did.clone(),
                    preview: truncate_preview(&text, CLIPBOARD_PREVIEW_CHARS),
                    char_count: text.chars().count(),
                    text,
                });
            }
        }
        Ok(None) => {}
        Err(mc_clipboard::sync::SyncError::Io(error)) => {
            eprintln!("<- clipboard write failed: {error}");
            if let Some(cb) = on_event
                && let Some(text) = packet.plain_text()
            {
                cb(crate::NativeEvent::ClipboardWriteFailed {
                    source_did: packet.source_did.clone(),
                    preview: truncate_preview(&text, CLIPBOARD_PREVIEW_CHARS),
                    text,
                });
            }
        }
        Err(error) => eprintln!("<- invalid clipboard packet: {error}"),
    }
}

/// Truncated text preview of the clipboard text being sent to a peer.
pub(crate) fn clipboard_packet_preview(pkt: &ClipPacket) -> String {
    pkt.plain_text()
        .map_or_default(|text| truncate_preview(&text, CLIPBOARD_PREVIEW_CHARS))
}

enum ProtectedFrame {
    Request(ConnectionRequest, ServiceKind),
    Accepted,
    Ignore,
}

fn inspect_port_request(private_data: &[u8]) -> Option<PortRequest> {
    match PortRequest::from_user_info(private_data) {
        Ok(Some(request)) => {
            println!(
                "<- embedded port request for peer channel {}",
                request.peer_channel
            );
            Some(request)
        }
        Ok(None) => {
            println!("<- no embedded port request");
            None
        }
        Err(error) => {
            eprintln!("<- channel port request: {error}");
            None
        }
    }
}

fn inspect_protected(key: &RecordKey, body: &[u8], response_sent: bool) -> ProtectedFrame {
    let plaintext = match key.open(body) {
        Ok(plaintext) => plaintext,
        Err(error) => {
            eprintln!("<- could not open protected logical frame: {error}");
            return ProtectedFrame::Ignore;
        }
    };
    if response_sent {
        return match logical::response_ack_status(&plaintext) {
            Ok(status) => {
                println!("<- authenticated logical acknowledgement, status {status}");
                if status == 0 {
                    ProtectedFrame::Accepted
                } else {
                    ProtectedFrame::Ignore
                }
            }
            Err(error) => {
                eprintln!("<- unexpected authenticated frame: {error}");
                ProtectedFrame::Ignore
            }
        };
    }
    let request = match ConnectionRequest::decode(&plaintext) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("<- invalid authenticated logical request: {error}");
            return ProtectedFrame::Ignore;
        }
    };
    println!(
        "<- authenticated logical request for {:?}, {} bytes ({} bytes of service data)",
        request.service,
        plaintext.len(),
        request.private_data.len()
    );
    if let Some(kind) = classify_service(&request.service) {
        ProtectedFrame::Request(request, kind)
    } else {
        ProtectedFrame::Ignore
    }
}

#[allow(clippy::too_many_arguments)]
fn open_channel_socket(
    key: &RecordKey,
    request: &PortRequest,
    peer_seq: u8,
    service_kind: ServiceKind,
    receive_files: bool,
    auto_accept: bool,
    inbox_dir: PathBuf,
    trust_state: &TrustRuntimeState,
) -> Result<(ChannelSocket, Vec<u8>), Box<dyn std::error::Error>> {
    let socket = UdpSocket::bind(("0.0.0.0", 0))?;
    socket.set_nonblocking(true)?;
    let mut random = [0; 32];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| io::Error::other("could not generate the channel random value"))?;
    let plaintext = channel::port_response(
        request.peer_channel,
        PROBE_CHANNEL_ID,
        socket.local_addr()?.port(),
        &random,
    );
    let mut body = vec![peer_seq, 1];
    body.extend_from_slice(&key.seal(&plaintext)?);
    let packet = Envelope::new(KIND_ENCRYPTED, body).to_vec();
    let trust_session = (service_kind == ServiceKind::TrustService).then(|| {
        TrustChannelSession::new(
            &trust_state.identity_did,
            &trust_state.user_id,
            trust_state.rsa_pub_pkcs1.clone(),
            trust_state.touch_id_available,
        )
    });
    let channel = ChannelSocket {
        socket,
        endpoint: Endpoint::new(),
        transport_key: RecordKey::new(&request.transport_key),
        remote: None,
        service_kind,
        logical_tx: 0,
        local_seq: 0,
        peer_seq: u64::from(peer_seq),
        negotiated: false,
        pending_handshake_at: None,
        peer_mtu: usize::try_from(DEFAULT_CHANNEL_MTU).unwrap_or(65_280),
        file_policy: IncomingFilePolicy::from_flags(receive_files, auto_accept, false),
        pending_file_offer: None,
        inbox_dir,
        reassembler: FragmentReassembler::new(),
        byte_stream: ByteStreamReassembler::new(),
        next_control_serial: 0,
        express_server: None,
        received_files: Vec::new(),
        completed_tasks: 0,
        transfer_manifest: None,
        active_transfer_streams: HashMap::new(),
        completed_transfer_streams: HashMap::new(),
        trust_session,
        hardware_inbox: std::collections::VecDeque::new(),
        synergy_incoming: HashMap::new(),
        synergy_events: std::collections::VecDeque::new(),
    };
    Ok((channel, packet))
}

fn sanitize_synergy_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|n| !n.is_empty() && *n != "." && *n != "..");
    base.unwrap_or("drag-file").to_owned()
}

fn publish_staged_file(temp_path: &Path, inbox_dir: &Path, filename: &str) -> io::Result<PathBuf> {
    let clean = sanitize_synergy_filename(filename);
    let stem = Path::new(&clean)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&clean);
    let ext = Path::new(&clean).extension().and_then(|e| e.to_str());
    for attempt in 0..1000_u32 {
        let candidate = if attempt == 0 {
            inbox_dir.join(&clean)
        } else if let Some(ext) = ext {
            inbox_dir.join(format!("{stem}-{attempt}.{ext}"))
        } else {
            inbox_dir.join(format!("{stem}-{attempt}"))
        };
        match std::fs::hard_link(temp_path, &candidate) {
            Ok(()) => {
                let _ = std::fs::remove_file(temp_path);
                return Ok(candidate);
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        ErrorKind::AlreadyExists,
        "too many conflicting synergy filenames",
    ))
}

fn hex_digest(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn send(socket: &UdpSocket, to: SocketAddr, datagrams: Vec<Vec<u8>>) -> io::Result<()> {
    for datagram in datagrams {
        socket.send_to(&datagram, to)?;
    }
    Ok(())
}

fn offered_service(frame: &Announcement) -> Option<ServiceKind> {
    if frame.category != 5 {
        return None;
    }
    frame
        .services
        .iter()
        .find_map(|service| classify_service(&service.name))
}

fn classify_service(raw: &str) -> Option<ServiceKind> {
    if raw == super::native_send::SERVICE_LYRA_MESH {
        return Some(ServiceKind::Mesh);
    }
    // The phone opens the clipboard channel under one of several package
    // aliases depending on its HyperOS build. We advertise both the
    // `com.milink.service` and `pcmanager` service names, so recognise the
    // full set instead of silently dropping offers for an alias.
    if matches!(
        raw,
        CLIPBOARD_SERVICE
            | "pcmanager:universalClipboard"
            | "com.xiaomi.hyperConnect:universalClipboard"
    ) {
        return Some(ServiceKind::Clipboard);
    }
    if raw == mc_mirror::wire::SERVICE_TRUST_SERVICE {
        return Some(ServiceKind::TrustService);
    }
    if raw == "com.milink.service:cameraP2P" {
        return Some(ServiceKind::CameraP2p);
    }
    if raw == "com.milink.service:distributedHardware" {
        return Some(ServiceKind::DistributedHardware);
    }
    if raw == mc_mirror::wire::SERVICE_MIRROR_SYNERGY || raw == mc_mirror::wire::SERVICE_PC_SYNERGY
    {
        return Some(ServiceKind::Synergy);
    }
    if ServiceName::parse(raw).is_some_and(|name| {
        matches!(
            name.app(),
            AppId::HyperConnect | AppId::MiShareConnectivity | AppId::PcManager
        ) && name.service() == FILE_TRANSFER_SERVICE
    }) {
        return Some(ServiceKind::FileTransfer);
    }
    None
}

fn incoming_hello(datagram: &[u8], now: u32) -> Option<(Endpoint, Hello)> {
    let mut endpoint = Endpoint::new();
    let messages = endpoint.receive(datagram, now).ok()?;
    let request = messages.into_iter().find_map(|message| {
        let hello = Hello::parse(&message.bytes).ok()?;
        (hello.role == 1
            && hello.body_field == 3
            && DidShort::parse(&hello.device.device_id).is_ok())
        .then_some(hello)
    })?;
    Some((endpoint, request))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_express::live::ExpressDataClient;
    use mc_identity::device_key::DeviceKey;
    use mc_proto::channel::PortResponse;
    use mc_proto::file_send::FileInfo;
    use mc_proto::hello::DeviceInfo;

    #[test]
    fn manifest_matching_tolerates_document_metadata_differences() {
        let manifest = IncomingTransfer::new(
            "document-task".to_owned(),
            vec![FileInfo {
                name: "年度总结.pdf".to_owned(),
                size: 1_200,
                id: "provider-file-id".to_owned(),
                hash: String::new(),
                mime_type: "application/pdf".to_owned(),
            }],
        );
        let stream = StreamSend {
            reserved: 0,
            stream_id: 4,
            content_length: 2_048,
            filename: r"content://provider/年度总结.pdf".to_owned(),
            mime_type: "application/pdf".to_owned(),
            extra: "different-local-id".to_owned(),
        };

        assert_eq!(
            manifest.match_stream(&stream),
            Some(0),
            "a document provider may expose a different size, path prefix, or file id"
        );

        let unrelated = StreamSend {
            filename: "another.docx".to_owned(),
            extra: "unrelated".to_owned(),
            ..stream
        };
        assert_eq!(manifest.match_stream(&unrelated), None);
    }

    #[test]
    fn pcmanager_file_offer_is_recognized_as_file_transfer() {
        assert_eq!(
            classify_service("pcmanager:miLyraShareTransfer"),
            Some(ServiceKind::FileTransfer),
            "phone -> Windows file offers use the PC manager app id"
        );
        assert_eq!(
            classify_service("com.miui.mishare.connectivity:miLyraShareTransfer"),
            Some(ServiceKind::FileTransfer)
        );
        assert_eq!(
            classify_service("pcmanager:synergy"),
            Some(ServiceKind::Synergy)
        );
        assert_eq!(
            classify_service("pcmanager:universalClipboard"),
            Some(ServiceKind::Clipboard)
        );
        assert_eq!(
            classify_service("com.xiaomi.hyperConnect:universalClipboard"),
            Some(ServiceKind::Clipboard)
        );
        assert_eq!(classify_service("pcmanager:unknown"), None);
    }

    #[test]
    fn clipboard_io_failure_is_reported_and_identical_packet_can_retry() {
        use std::cell::{Cell, RefCell};
        struct BusyOnce(Cell<bool>);
        impl Pasteboard for BusyOnce {
            fn read_text(&self) -> std::io::Result<Option<String>> {
                Ok(None)
            }
            fn write_text(&self, _: &str) -> std::io::Result<()> {
                if self.0.replace(false) {
                    return Err(std::io::Error::other("busy"));
                }
                Ok(())
            }
            fn is_sensitive(&self) -> bool {
                false
            }
        }
        let mut receiver = ClipboardBridge::new("desktop", BusyOnce(Cell::new(true))).unwrap();
        let mut sender = ClipboardBridge::new("phone", NoopPasteboard::new()).unwrap();
        let full = "文".repeat(CLIPBOARD_PREVIEW_CHARS + 30);
        let packet = sender.push_local_text(&full).unwrap();
        let events = RefCell::new(Vec::new());
        let emit = |event| events.borrow_mut().push(event);
        apply_incoming_clipboard(&mut receiver, &packet, Some(&emit));
        apply_incoming_clipboard(&mut receiver, &packet, Some(&emit));
        assert!(matches!(events.borrow().as_slice(), [
            crate::NativeEvent::ClipboardWriteFailed { text, preview, .. },
            crate::NativeEvent::ClipboardReceived { text: retried, .. }
        ] if *text == full && *retried == full && preview.ends_with('…')));
    }

    #[test]
    fn clipboard_packet_preview_truncates_the_sent_text() {
        let long = "长".repeat(CLIPBOARD_PREVIEW_CHARS + 5);
        let msg = BroadcastMessage::from_text(&long);
        let (base, extend) = msg.encode();
        let long_pkt = ClipPacket {
            sequence: 1,
            source_did: String::new(),
            base,
            extend,
            full_text: Some(long),
        };
        let preview = clipboard_packet_preview(&long_pkt);
        assert_eq!(preview.chars().count(), CLIPBOARD_PREVIEW_CHARS + 1);
        assert!(preview.ends_with('…'), "{preview}");

        let short = BroadcastMessage::from_text("短文本");
        let (base, extend) = short.encode();
        let short_pkt = ClipPacket {
            sequence: 2,
            source_did: String::new(),
            base,
            extend,
            full_text: None,
        };
        assert_eq!(clipboard_packet_preview(&short_pkt), "短文本");
    }

    #[test]
    fn transient_udp_receive_errors_are_retried() {
        for kind in [
            ErrorKind::WouldBlock,
            ErrorKind::TimedOut,
            ErrorKind::Interrupted,
            ErrorKind::ConnectionReset,
            ErrorKind::ConnectionAborted,
            ErrorKind::ConnectionRefused,
        ] {
            assert!(
                crate::udp_recv_error_is_benign(&io::Error::from(kind)),
                "{kind:?} must not terminate the receiver"
            );
        }
        assert!(!crate::udp_recv_error_is_benign(&io::Error::from(
            ErrorKind::InvalidInput
        )));
    }

    #[test]
    fn logical_conn_disconnect_clears_a_zombie_synced_mesh() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let remote: SocketAddr = "127.0.0.1:40001".parse().unwrap();
        let mut link = Link {
            endpoint: Endpoint::new(),
            remote,
            peer_did: "12345678".to_owned(),
            peer_account_hash: "0000".to_owned(),
            last_seen: Instant::now(),
            keepalive_enabled: true,
            last_ping: Instant::now(),
            offer: OfferStage::Idle,
            outbound_mesh: None,
            outbound_synergy: None,
            next_local_seq: 1,
            channel_sockets: Vec::new(),
            mesh: Some(MeshChannel {
                app_query: None,
                subscription: Subscription::default(),
                notifications_denied: false,
                reactive_unsub_sent: HashSet::new(),
                account_peer: DidShort::parse("12345678").ok(),
                tx: 0x1234_5678,
                local_seq: 1,
                peer_seq: 1,
                mc_seq: 1,
                key: Box::new(RecordKey::new(&[0_u8; 32])),
                synced: true,
                pending_sync: None,
            }),
            mesh_disconnected: false,
        };
        let trust_state = TrustRuntimeState::new("TESTMAC1".to_owned(), String::new());
        let inbox = std::env::temp_dir();
        let ctx = InboundContext {
            socket: &socket,
            now: 1_000,
            local_name: "Test Mac",
            offer_mode: OfferMode::Observe,
            inbox_dir: inbox.as_path(),
            synergy_staging_dir: None,
            auto_accept: false,
            identity_bundle: None,
            trust_state: &trust_state,
            on_event: None,
        };
        let mut notif_state = NotificationRuntimeState::new(false, notification_config_path());
        // A disconnect for a sibling logical channel (different tx and seq 2)
        // must NOT tear down the live 00150323 Mesh.
        let other_disconnect = Message {
            kind: Some(announce::KIND),
            bytes: announce::build_disconnect_with_seq(0x9999_8888, 2, 2),
        };
        link.handle_announcement(&other_disconnect, &ctx, &mut notif_state)
            .unwrap();
        assert!(
            link.mesh.is_some(),
            "disconnect for another logical channel must keep Mesh alive"
        );
        assert!(!link.mesh_disconnected);

        let message = Message {
            kind: Some(announce::KIND),
            bytes: announce::build_disconnect(0x1234_5678),
        };

        link.handle_announcement(&message, &ctx, &mut notif_state)
            .unwrap();

        assert!(link.mesh.is_none(), "category 4 must drop the logical Mesh");
        assert!(
            link.mesh_disconnected,
            "the receiver must emit a reconnect signal"
        );
        assert!(
            !link.keepalive_enabled,
            "idle link without channels should stop keepalive after Mesh drop"
        );
    }

    #[cfg(windows)]
    #[test]
    fn receiver_keeps_serving_after_a_windows_udp_connection_reset() {
        use std::net::Ipv4Addr;

        fn arm_reset(socket: &UdpSocket) -> bool {
            let Ok(closed) = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) else {
                return false;
            };
            let closed_addr = closed.local_addr().expect("bound closed probe socket");
            drop(closed);
            if socket.send_to(b"x", closed_addr).is_err() {
                return false;
            }
            // Let the loopback ICMP Port Unreachable queue WSAECONNRESET.
            std::thread::sleep(Duration::from_millis(100));
            true
        }

        // Only assert the receiver behavior where this Windows environment
        // actually delivers the reset; unusual network configurations may not.
        let probe = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        probe
            .set_read_timeout(Some(Duration::from_millis(400)))
            .unwrap();
        if !arm_reset(&probe) {
            return;
        }
        let mut buf = [0_u8; 8];
        if !matches!(
            probe.recv_from(&mut buf),
            Err(error) if error.kind() == ErrorKind::ConnectionReset
        ) {
            return;
        }

        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        assert!(arm_reset(&socket), "failed to queue WSAECONNRESET");

        // A valid phone Hello queued behind the reset must still be greeted
        // once the receiver survives and reads the next datagram.
        let phone = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut phone_ep = Endpoint::new();
        let hello = Hello {
            role: 1,
            body_field: 3,
            device: DeviceInfo {
                device_id: "12345678".to_owned(),
                ..DeviceInfo::default()
            },
            ..Hello::default()
        };
        for datagram in phone_ep.send_datagrams(&hello.to_bytes(), 10).unwrap() {
            phone
                .send_to(&datagram, socket.local_addr().unwrap())
                .unwrap();
        }

        let options = ReceiveOptions {
            template: None,
            identity: DidShort::parse("0F1E2D3C").unwrap(),
            name: "reset-test",
            phone: None,
            port: 0,
            duration: Some(Duration::from_millis(300)),
            offer_mode: OfferMode::ReceiveFiles,
            inbox_dir: std::env::temp_dir(),
            auto_accept: true,
            clipboard: false,
            external_clipboard: false,
            notification_sync: false,
            discoverable_by_everyone: true,
            identity_bundle: None,
        };
        let stop = std::sync::atomic::AtomicBool::new(false);
        let outcome = run_udp_loop_with_clipboard_and_events::<NoopPasteboard>(
            &socket, None, &options, None, &stop, None, None,
        );
        let summary = outcome
            .unwrap_or_else(|error| panic!("WSAECONNRESET terminated the receiver: {error}"));
        assert_eq!(
            summary.greeted, 1,
            "the Hello queued after WSAECONNRESET was not processed"
        );
    }

    #[test]
    fn answers_the_phone_initiated_hello_and_acks_its_sequence() {
        let request = Hello {
            role: 1,
            body_field: 3,
            device: DeviceInfo {
                device_id: "12345678".to_owned(),
                ..DeviceInfo::default()
            },
            ..Hello::default()
        };
        let mut phone = Endpoint::new();
        let packet = phone.send(&request.to_bytes(), 10).unwrap();
        let (mut mac, decoded) = incoming_hello(&packet, 15).unwrap();
        assert_eq!(decoded, request);
        let identity = DidShort::parse("11223344").unwrap();
        let answer = HelloRole::Responder.build(identity, "Test Mac", "0000");
        let answer = phone
            .receive(&mac.send(&answer.to_bytes(), 20).unwrap(), 25)
            .unwrap();
        let answer = Hello::parse(&answer[0].bytes).unwrap();
        assert_eq!((answer.role, answer.body_field), (2, 4));
        assert_eq!(answer.device.device_id, identity.to_text());
        assert_eq!(answer.device.account_hash, "0000");
        assert_eq!(phone.session().in_flight(), 0);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn mirror_primary_accepts_phone_share_when_hyperos_reuses_its_mesh_registration() {
        use std::cell::RefCell;

        let staging = std::env::temp_dir().join(format!("mcl-mirror-share-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging).unwrap();

        let mac_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        mac_sock.set_nonblocking(true).unwrap();
        let phone_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        phone_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let phone_addr = phone_sock.local_addr().unwrap();

        let mut phone_ep = Endpoint::new();
        let mut now = 10_u32;
        let bridge = RefCell::new(MirrorPrimaryBridge {
            socket: mac_sock,
            session: Link {
                endpoint: Endpoint::new(),
                remote: phone_addr,
                peer_did: "12345678".to_owned(),
                peer_account_hash: "0000".to_owned(),
                last_seen: Instant::now(),
                keepalive_enabled: false,
                last_ping: Instant::now(),
                offer: OfferStage::Idle,
                outbound_mesh: None,
                outbound_synergy: None,
                next_local_seq: 1,
                channel_sockets: Vec::new(),
                mesh: None,
                mesh_disconnected: false,
            },
            trust_state: TrustRuntimeState::new("TESTMAC1".to_owned(), String::new()),
            started: Instant::now(),
            local_name: "MCL Mirror".to_owned(),
            pending_messages: Vec::new(),
            drag_staging_dir: staging.clone(),
            receive_file_offers: false,
            file_control: None,
            require_approval: false,
            file_inbox_dir: None,
        });
        // The cast pre-registration makes HyperOS choose this primary, so it
        // must be able to accept the file offer, not only confirm the link.
        bridge.borrow_mut().enable_file_receive(staging.clone());
        let (tx, offers) = std::sync::mpsc::channel();
        let router = std::sync::Arc::new(MirrorFileRouter::new(move |event| {
            let _ = tx.send(event);
        }));
        router.update(&ServiceCommand::SetTransferApproval {
            require_approval: true,
        });
        bridge
            .borrow_mut()
            .attach_file_router(std::sync::Arc::clone(&router));
        let events: RefCell<Vec<crate::NativeEvent>> = RefCell::new(Vec::new());

        let mut primary_exchange = |payload: &[u8], now: &mut u32| -> Vec<Message> {
            let mut pbuffer = [0_u8; 4096];
            *now += 10;
            let mac_addr = bridge.borrow().socket.local_addr().unwrap();
            send(
                &phone_sock,
                mac_addr,
                phone_ep.send_datagrams(payload, *now).unwrap(),
            )
            .unwrap();
            let mut out = Vec::new();
            for _ in 0..6 {
                std::thread::sleep(Duration::from_millis(2));
                bridge
                    .borrow_mut()
                    .poll(None, &|ev| events.borrow_mut().push(ev))
                    .unwrap();
                loop {
                    match phone_sock.recv_from(&mut pbuffer) {
                        Ok((n, _)) => {
                            out.extend(phone_ep.receive(&pbuffer[..n], *now).unwrap());
                            send(
                                &phone_sock,
                                mac_addr,
                                phone_ep.flush_datagrams(*now).unwrap(),
                            )
                            .unwrap();
                        }
                        Err(error)
                            if matches!(
                                error.kind(),
                                ErrorKind::WouldBlock | ErrorKind::TimedOut
                            ) =>
                        {
                            break;
                        }
                        Err(error) => panic!("{error}"),
                    }
                }
            }
            out
        };

        let tx = 1_764_154_901_000_u64;
        let offer = announce::build_service_offer("pcmanager:miLyraShareTransfer", tx);
        let replies = primary_exchange(&offer, &mut now);
        assert_eq!(Announcement::parse(&replies[0].bytes).unwrap().category, 5);

        let replies = primary_exchange(&announce::build_file_status_request(tx), &mut now);
        assert_eq!(
            Announcement::parse(&replies[0].bytes)
                .unwrap()
                .file_auth_response,
            Some(announce::FileAuthResponse::Status(203))
        );

        let phone_key = DeviceKey::generate();
        let phone_random = [0x3c_u8; 32];
        let replies = primary_exchange(
            &announce::build_file_key_request(&phone_random, &phone_key.public_point(), tx),
            &mut now,
        );
        let key_resp = Announcement::parse(&replies[0].bytes).unwrap();
        let peer_pub = match key_resp.file_auth_response {
            Some(announce::FileAuthResponse::Key(peer)) => peer,
            other => panic!("expected peer public key response, got {other:?}"),
        };
        let phone_record_key =
            RecordKey::finish_initiator(&phone_key, &phone_random, &peer_pub).unwrap();

        let port_req = PortRequest {
            peer_channel: 7,
            transport_key: [0x2a; 32],
            initiator_random: vec![0x1b; 32],
        };
        let logi_req = ConnectionRequest {
            service: "pcmanager:miLyraShareTransfer".to_owned(),
            private_data: port_req.to_user_info(0),
        }
        .encode();
        let protected_req =
            announce::wrap_protected(tx, &phone_record_key.seal(&logi_req).unwrap());
        let replies = primary_exchange(&protected_req, &mut now);
        let mac_logi_resp = Announcement::parse(&replies[0].bytes).unwrap();
        let opened = phone_record_key
            .open(mac_logi_resp.protected_body.as_deref().unwrap())
            .unwrap();
        assert_eq!(logical::connection_response_status(&opened).unwrap().0, 0);

        let protected_ack = announce::wrap_protected(
            tx,
            &phone_record_key.seal(&logical::response_ack(0)).unwrap(),
        );
        let replies = primary_exchange(&protected_ack, &mut now);
        let (env, _) = Envelope::parse(&replies[0].bytes).unwrap();
        let port_response =
            PortResponse::decode(&phone_record_key.open(&env.body[2..]).unwrap()).unwrap();
        assert_eq!(port_response.peer_channel, 7);
        assert_eq!(port_response.local_channel, PROBE_CHANNEL_ID);

        let phone_ch_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        phone_ch_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mac_ch_addr: SocketAddr = format!("127.0.0.1:{}", port_response.local_port)
            .parse()
            .unwrap();
        let mut phone_ch_ep = Endpoint::new();
        let transport_key = RecordKey::new(&port_req.transport_key);

        let mut channel_pump = |outgoing: Option<&[u8]>, now: &mut u32| -> Vec<Vec<u8>> {
            let mut cbuf = [0_u8; 4096];
            *now += 10;
            if let Some(raw) = outgoing {
                send(
                    &phone_ch_sock,
                    mac_ch_addr,
                    phone_ch_ep.send_datagrams(raw, *now).unwrap(),
                )
                .unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
            bridge
                .borrow_mut()
                .poll(None, &|ev| events.borrow_mut().push(ev))
                .unwrap();
            let mut out = Vec::new();
            loop {
                match phone_ch_sock.recv_from(&mut cbuf) {
                    Ok((n, _)) => {
                        for msg in phone_ch_ep.receive(&cbuf[..n], *now).unwrap() {
                            out.push(msg.bytes);
                        }
                        send(
                            &phone_ch_sock,
                            mac_ch_addr,
                            phone_ch_ep.flush_datagrams(*now).unwrap(),
                        )
                        .unwrap();
                    }
                    Err(error)
                        if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                    {
                        break;
                    }
                    Err(error) => panic!("{error}"),
                }
            }
            out
        };

        let negotiation = SocketNegotiation {
            target_channel: port_response.local_channel,
            sync_send: true,
            mtu: DEFAULT_CHANNEL_MTU,
        }
        .encode();
        let ch_msgs = channel_pump(Some(&negotiation), &mut now);
        assert_eq!(ch_msgs.len(), 1);
        assert_eq!(
            SocketNegotiationResponse::decode(&ch_msgs[0])
                .unwrap()
                .channel_id,
            PROBE_CHANNEL_ID
        );

        let mut handshake_raw = None;
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(15));
            let msgs = channel_pump(None, &mut now);
            if let Some(first) = msgs.into_iter().next() {
                handshake_raw = Some(first);
                break;
            }
        }
        let handshake_bytes = socket_crypto::open(&transport_key, &handshake_raw.unwrap()).unwrap();
        let ChannelPayload::Bytes(handshake_express) =
            ChannelPayload::decode(&handshake_bytes).unwrap()
        else {
            panic!("expected ChannelPayload::Bytes");
        };
        let handshake =
            ExpressHandshake::decode(ExpressFrame::decode(&handshake_express).unwrap()).unwrap();
        assert!(handshake.data_port != 0);
        assert_eq!(handshake.trans_key.len(), 16);

        let send_express = |express_raw: &[u8]| -> Vec<u8> {
            let cf = ChannelPayload::Bytes(express_raw.to_vec()).encode();
            socket_crypto::seal(&transport_key, &cf).unwrap()
        };
        let decode_express = |raw: &[u8]| -> ExpressFrame<'static> {
            let ch = socket_crypto::open(&transport_key, raw).unwrap();
            let ChannelPayload::Bytes(eb) = ChannelPayload::decode(&ch).unwrap() else {
                panic!("expected Bytes");
            };
            let leaked: &'static [u8] = Box::leak(eb.into_boxed_slice());
            ExpressFrame::decode(leaked).unwrap()
        };

        let file_bytes: Vec<u8> = (0..(64 * 1024))
            .map(|i| u8::try_from((i * 23 + 7) % 251).unwrap())
            .collect();
        let request = FileSendRequest {
            version: 1,
            device_name: "Xiaomi 16".to_owned(),
            task_id: "550e8400-e29b-41d4-a716-446655440001".to_owned(),
            thumbnail: Vec::new(),
            files: vec![FileInfo {
                name: "shared-while-casting.jpg".to_owned(),
                size: file_bytes.len() as u64,
                id: "1".to_owned(),
                hash: String::new(),
                mime_type: "image/jpeg".to_owned(),
            }],
        }
        .encode_envelope();
        let req_chunks = ByteStreamChunk::encode_all(0, &request);
        let ch_msgs = channel_pump(Some(&send_express(&req_chunks[0])), &mut now);
        assert!(
            ch_msgs.is_empty(),
            "must wait for approval even during casting"
        );
        let crate::NativeEvent::FileTransferApprovalRequested { offer_id, .. } =
            offers.try_recv().unwrap()
        else {
            panic!("expected a desktop approval prompt")
        };
        router.update(&ServiceCommand::RespondFileOffer {
            offer_id: offer_id + 1,
            accept: true,
        });
        assert_eq!(channel_pump(None, &mut now), Vec::<Vec<u8>>::new());
        router.update(&ServiceCommand::RespondFileOffer {
            offer_id,
            accept: true,
        });
        let ch_msgs = channel_pump(None, &mut now);
        assert_eq!(ch_msgs.len(), 1);
        let accept = ByteStreamChunk::decode(decode_express(&ch_msgs[0])).unwrap();
        let accept_proto = FileSendProtocol::decode(&accept.data).unwrap();
        assert_eq!(accept_proto.msg_type, TYPE_SEND_REQUEST_RESPONSE);
        assert_eq!(
            FileSendRequestResponse::decode(&accept_proto.data)
                .unwrap()
                .reject_reason,
            0,
            "the mirror primary must accept the share that HyperOS routes to it"
        );

        let stream_send = StreamSend {
            reserved: 0,
            stream_id: 29,
            content_length: i64::try_from(file_bytes.len()).unwrap(),
            filename: "shared-while-casting.jpg".to_owned(),
            mime_type: "image/jpeg".to_owned(),
            extra: String::new(),
        }
        .encode();
        let ch_msgs = channel_pump(Some(&send_express(&stream_send)), &mut now);
        assert_eq!(ch_msgs.len(), 1);
        assert_eq!(
            StreamRcvBegin::decode(decode_express(&ch_msgs[0])).unwrap(),
            StreamRcvBegin {
                serial: 1,
                stream_id: 29,
                mode: 2
            }
        );

        let data_addr: SocketAddr = format!("127.0.0.1:{}", handshake.data_port)
            .parse()
            .unwrap();
        let mut data_client =
            ExpressDataClient::connect(data_addr, &handshake.trans_key, 4).unwrap();
        assert_eq!(
            data_client
                .send_stream(29, &mut file_bytes.as_slice(), 16 * 1024)
                .unwrap(),
            file_bytes.len() as u64
        );
        data_client.close();

        let mut received_end = None;
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(20));
            let msgs = channel_pump(None, &mut now);
            if let Some(first) = msgs.first() {
                received_end = Some(StreamRcvEnd::decode(decode_express(first)).unwrap());
                break;
            }
        }
        assert_eq!(
            received_end,
            Some(StreamRcvEnd {
                serial: 2,
                stream_id: 29,
                result: 1
            })
        );

        // Drain one more tick so the bridge reports the completed file.
        std::thread::sleep(Duration::from_millis(10));
        let _ = channel_pump(None, &mut now);
        drop(channel_pump);
        drop(primary_exchange);
        assert_eq!(
            std::fs::read(staging.join("shared-while-casting.jpg")).unwrap(),
            file_bytes
        );
        let events = events.into_inner();
        assert!(events.iter().any(|event| matches!(
            event,
            crate::NativeEvent::FileReceived { filename, bytes, .. }
                if filename == "shared-while-casting.jpg"
                    && *bytes == file_bytes.len() as u64
        )));
        let _ = std::fs::remove_dir_all(&staging);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn full_loopback_native_file_receive_from_simulated_phone() {
        let inbox = std::env::temp_dir().join(format!("mcl-native-recv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&inbox);
        std::fs::create_dir_all(&inbox).unwrap();

        let mac_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        mac_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mac_addr = mac_sock.local_addr().unwrap();

        let phone_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        phone_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let phone_addr = phone_sock.local_addr().unwrap();

        let identity = DidShort::parse("0F1E2D3C").unwrap();
        let mut phone_ep = Endpoint::new();
        let mut now: u32 = 10;

        // 1. Hello exchange
        let hello = Hello {
            role: 1,
            body_field: 3,
            device: DeviceInfo {
                device_id: "12345678".to_owned(),
                ..DeviceInfo::default()
            },
            ..Hello::default()
        };
        send(
            &phone_sock,
            mac_addr,
            phone_ep.send_datagrams(&hello.to_bytes(), now).unwrap(),
        )
        .unwrap();

        let mut buf = [0_u8; 4096];
        let (len, from) = mac_sock.recv_from(&mut buf).unwrap();
        assert_eq!(from, phone_addr);
        let (mut mac_ep, _) = incoming_hello(&buf[..len], now).unwrap();
        send(
            &mac_sock,
            phone_addr,
            mac_ep
                .send_datagrams(
                    &HelloRole::Responder
                        .build(identity, "MCL Native", "0000")
                        .to_bytes(),
                    now,
                )
                .unwrap(),
        )
        .unwrap();
        let mut link = Link {
            endpoint: mac_ep,
            remote: phone_addr,
            peer_did: "11223344".to_owned(),
            peer_account_hash: "0000".to_owned(),
            last_seen: Instant::now(),
            keepalive_enabled: false,
            last_ping: Instant::now(),
            offer: OfferStage::Idle,
            outbound_mesh: None,
            outbound_synergy: None,
            next_local_seq: 1,
            channel_sockets: Vec::new(),
            mesh: None,
            mesh_disconnected: false,
        };

        // Drain phone hello response
        now += 10;
        let (len, _) = phone_sock.recv_from(&mut buf).unwrap();
        let msgs = phone_ep.receive(&buf[..len], now).unwrap();
        assert!(Hello::parse(&msgs[0].bytes).is_ok());

        // Helper to pump one primary round-trip from phone -> mac -> phone
        let mut trust_state = TrustRuntimeState::new("TESTMAC1".to_owned(), String::new());
        let mut primary_exchange = |payload: &[u8], now: &mut u32| -> Vec<Message> {
            *now += 10;
            send(
                &phone_sock,
                mac_addr,
                phone_ep.send_datagrams(payload, *now).unwrap(),
            )
            .unwrap();
            loop {
                match mac_sock.recv_from(&mut buf) {
                    Ok((n, _)) => {
                        let incoming = link.endpoint.receive(&buf[..n], *now).unwrap();
                        let mut notif_state =
                            NotificationRuntimeState::new(false, notification_config_path());
                        let ctx = InboundContext {
                            socket: &mac_sock,
                            now: *now,
                            local_name: "MCL Native",
                            offer_mode: OfferMode::ReceiveFiles,
                            inbox_dir: &inbox,
                            synergy_staging_dir: None,
                            auto_accept: true,
                            identity_bundle: None,
                            trust_state: &trust_state,
                            on_event: None,
                        };
                        for msg in incoming {
                            link.handle_message::<SystemPasteboard>(
                                &msg,
                                &ctx,
                                &mut notif_state,
                                None,
                            )
                            .unwrap();
                        }
                        send(
                            &mac_sock,
                            phone_addr,
                            link.endpoint.flush_datagrams(*now).unwrap(),
                        )
                        .unwrap();
                    }
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        break;
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            let mut out = Vec::new();
            loop {
                match phone_sock.recv_from(&mut buf) {
                    Ok((n, _)) => {
                        out.extend(phone_ep.receive(&buf[..n], *now).unwrap());
                        send(
                            &phone_sock,
                            mac_addr,
                            phone_ep.flush_datagrams(*now).unwrap(),
                        )
                        .unwrap();
                    }
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        break;
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            out
        };

        // 2. File offer -> offer ack
        let tx = 1_764_154_900_000_u64;
        let offer =
            announce::build_service_offer("com.xiaomi.hyperConnect:miLyraShareTransfer", tx);
        let replies = primary_exchange(&offer, &mut now);
        assert_eq!(Announcement::parse(&replies[0].bytes).unwrap().category, 5);

        // 3. Status query -> signed-out status (203)
        let replies = primary_exchange(&announce::build_file_status_request(tx), &mut now);
        assert_eq!(
            Announcement::parse(&replies[0].bytes)
                .unwrap()
                .file_auth_response,
            Some(announce::FileAuthResponse::Status(203))
        );

        // 4. ECDH key exchange
        let phone_key = DeviceKey::generate();
        let phone_random = [0x3c_u8; 32];
        let replies = primary_exchange(
            &announce::build_file_key_request(&phone_random, &phone_key.public_point(), tx),
            &mut now,
        );
        let key_resp = Announcement::parse(&replies[0].bytes).unwrap();
        let peer_pub = match key_resp.file_auth_response {
            Some(announce::FileAuthResponse::Key(peer)) => peer,
            other => panic!("expected peer public key response, got {other:?}"),
        };
        let phone_record_key =
            RecordKey::finish_initiator(&phone_key, &phone_random, &peer_pub).unwrap();

        // 5. Protected logical connection request carrying PortRequest
        let port_req = PortRequest {
            peer_channel: 7,
            transport_key: [0x2a; 32],
            initiator_random: vec![0x1b; 32],
        };
        let logi_req = ConnectionRequest {
            service: "com.xiaomi.hyperConnect:miLyraShareTransfer".to_owned(),
            private_data: port_req.to_user_info(0),
        }
        .encode();
        let protected_req =
            announce::wrap_protected(tx, &phone_record_key.seal(&logi_req).unwrap());
        let replies = primary_exchange(&protected_req, &mut now);
        let mac_logi_resp = Announcement::parse(&replies[0].bytes).unwrap();
        let opened_resp = phone_record_key
            .open(mac_logi_resp.protected_body.as_deref().unwrap())
            .unwrap();
        assert_eq!(
            logical::connection_response_status(&opened_resp).unwrap().0,
            0
        );

        // 6. Protected logical ACK -> receives kind-41 PortResponse
        let protected_ack = announce::wrap_protected(
            tx,
            &phone_record_key.seal(&logical::response_ack(0)).unwrap(),
        );
        let replies = primary_exchange(&protected_ack, &mut now);
        assert_eq!(replies[0].kind, Some(KIND_ENCRYPTED));
        let (env, _) = Envelope::parse(&replies[0].bytes).unwrap();
        let port_resp_plain = phone_record_key.open(&env.body[2..]).unwrap();
        let port_resp = PortResponse::decode(&port_resp_plain).unwrap();
        assert_eq!(port_resp.peer_channel, 7);
        assert_eq!(port_resp.local_channel, PROBE_CHANNEL_ID);
        assert!(port_resp.local_port != 0);

        // 7. Secondary UDP/KCP channel: SocketNegotiation -> selector 4 + TlvHandshake
        let phone_ch_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        phone_ch_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mac_ch_addr: SocketAddr = format!("127.0.0.1:{}", port_resp.local_port)
            .parse()
            .unwrap();
        let mut phone_ch_ep = Endpoint::new();
        let transport_key = RecordKey::new(&port_req.transport_key);

        let mut channel_pump = |outgoing: Option<&[u8]>, now: &mut u32| -> Vec<Vec<u8>> {
            *now += 10;
            if let Some(raw) = outgoing {
                send(
                    &phone_ch_sock,
                    mac_ch_addr,
                    phone_ch_ep.send_datagrams(raw, *now).unwrap(),
                )
                .unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
            link.poll_channel_socket::<SystemPasteboard>(*now, &mut trust_state, None, None);
            let mut out = Vec::new();
            loop {
                match phone_ch_sock.recv_from(&mut buf) {
                    Ok((n, _)) => {
                        for msg in phone_ch_ep.receive(&buf[..n], *now).unwrap() {
                            out.push(msg.bytes);
                        }
                        send(
                            &phone_ch_sock,
                            mac_ch_addr,
                            phone_ch_ep.flush_datagrams(*now).unwrap(),
                        )
                        .unwrap();
                    }
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        break;
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            out
        };

        let neg = SocketNegotiation {
            target_channel: port_resp.local_channel,
            sync_send: true,
            mtu: DEFAULT_CHANNEL_MTU,
        }
        .encode();
        let ch_msgs = channel_pump(Some(&neg), &mut now);
        assert_eq!(ch_msgs.len(), 1);
        let neg_resp = SocketNegotiationResponse::decode(&ch_msgs[0]).unwrap();
        assert_eq!(neg_resp.channel_id, PROBE_CHANNEL_ID);

        // Wait for deferred Express TlvHandshake (~60ms)
        let mut hs_raw = None;
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(15));
            let msgs = channel_pump(None, &mut now);
            if let Some(first) = msgs.into_iter().next() {
                hs_raw = Some(first);
                break;
            }
        }
        let hs_ch_bytes = socket_crypto::open(&transport_key, &hs_raw.unwrap()).unwrap();
        let ChannelPayload::Bytes(hs_express) = ChannelPayload::decode(&hs_ch_bytes).unwrap()
        else {
            panic!("expected ChannelPayload::Bytes");
        };
        let hs = ExpressHandshake::decode(ExpressFrame::decode(&hs_express).unwrap()).unwrap();
        assert!(hs.data_port != 0);
        assert_eq!(hs.trans_key.len(), 16);

        let send_express_from_phone = |express_raw: &[u8]| -> Vec<u8> {
            let cf = ChannelPayload::Bytes(express_raw.to_vec()).encode();
            socket_crypto::seal(&transport_key, &cf).unwrap()
        };

        let decode_express_from_mac = |raw: &[u8]| -> ExpressFrame<'static> {
            let ch = socket_crypto::open(&transport_key, raw).unwrap();
            let ChannelPayload::Bytes(eb) = ChannelPayload::decode(&ch).unwrap() else {
                panic!("expected Bytes");
            };
            let leaked: &'static [u8] = Box::leak(eb.into_boxed_slice());
            ExpressFrame::decode(leaked).unwrap()
        };

        // 8. Phone sends FileSendRequest -> Mac auto-accepts with 6-byte response
        let file_bytes: Vec<u8> = (0..(96 * 1024))
            .map(|i| u8::try_from((i * 19 + 3) % 251).unwrap())
            .collect();
        let req_pb = FileSendRequest {
            version: 1,
            device_name: "Xiaomi 16".to_owned(),
            task_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            thumbnail: Vec::new(),
            files: vec![FileInfo {
                name: "sunset.jpg".to_owned(),
                size: file_bytes.len() as u64,
                id: "1".to_owned(),
                hash: String::new(),
                mime_type: "image/jpeg".to_owned(),
            }],
        }
        .encode_envelope();
        let req_chunks = ByteStreamChunk::encode_all(0, &req_pb);
        let ch_msgs = channel_pump(Some(&send_express_from_phone(&req_chunks[0])), &mut now);
        assert_eq!(ch_msgs.len(), 1);
        let accept_chunk = ByteStreamChunk::decode(decode_express_from_mac(&ch_msgs[0])).unwrap();
        assert_eq!(accept_chunk.sn, 0);
        let accept_proto = FileSendProtocol::decode(&accept_chunk.data).unwrap();
        assert_eq!(accept_proto.msg_type, TYPE_SEND_REQUEST_RESPONSE);
        let accepted = FileSendRequestResponse::decode(&accept_proto.data).unwrap();
        assert_eq!(accepted.reject_reason, 0);
        assert_eq!(accepted.task_id, "550e8400-e29b-41d4-a716-446655440000");

        // 9. Phone sends StreamSend -> Mac replies StreamRcvBegin
        let stream_send_desc = StreamSend {
            reserved: 0,
            stream_id: 27,
            content_length: i64::try_from(file_bytes.len()).unwrap(),
            filename: "sunset.jpg".to_owned(),
            mime_type: "image/jpeg".to_owned(),
            extra: String::new(),
        };
        let stream_send = stream_send_desc.encode();
        let ch_msgs = channel_pump(Some(&send_express_from_phone(&stream_send)), &mut now);
        assert_eq!(ch_msgs.len(), 1);
        let begin = StreamRcvBegin::decode(decode_express_from_mac(&ch_msgs[0])).unwrap();
        assert_eq!(
            begin,
            StreamRcvBegin {
                serial: 1,
                stream_id: 27,
                mode: 2
            }
        );
        // A HyperOS sender retries the same manifest entry under a fresh
        // stream id while the first attempt is still active. That retry must
        // receive another RcvBegin, not a failure result.
        let retry_stream = StreamSend {
            stream_id: 28,
            ..stream_send_desc
        }
        .encode();
        let ch_msgs = channel_pump(Some(&send_express_from_phone(&retry_stream)), &mut now);
        assert_eq!(ch_msgs.len(), 1);
        assert_eq!(
            StreamRcvBegin::decode(decode_express_from_mac(&ch_msgs[0])).unwrap(),
            StreamRcvBegin {
                serial: 2,
                stream_id: 28,
                mode: 2
            }
        );

        // 10. Phone streams encrypted TCP streamlets over parallel connections
        let data_addr: SocketAddr = format!("127.0.0.1:{}", hs.data_port).parse().unwrap();
        let mut data_client = ExpressDataClient::connect(data_addr, &hs.trans_key, 4).unwrap();
        assert_eq!(
            data_client
                .send_stream(27, &mut file_bytes.as_slice(), 16 * 1024)
                .unwrap(),
            file_bytes.len() as u64
        );
        assert_eq!(
            data_client
                .send_stream(28, &mut file_bytes.as_slice(), 16 * 1024)
                .unwrap(),
            file_bytes.len() as u64
        );
        data_client.close();

        // Wait briefly for ExpressDataServer to finish writing & publish, then poll Mac
        let mut rcv_ends = Vec::new();
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(20));
            for msg in channel_pump(None, &mut now) {
                rcv_ends.push(StreamRcvEnd::decode(decode_express_from_mac(&msg)).unwrap());
            }
            if [27, 28]
                .into_iter()
                .all(|stream_id| rcv_ends.iter().any(|end| end.stream_id == stream_id))
            {
                break;
            }
        }
        for stream_id in [27, 28] {
            assert!(rcv_ends.contains(&StreamRcvEnd {
                serial: if stream_id == 27 { 4 } else { 3 },
                stream_id,
                result: 1
            }));
        }
        // A retried StreamSnd for the same manifest entry must re-ack, not
        // create a second file (`sunset (1).jpg`).
        let dup_msgs = channel_pump(Some(&send_express_from_phone(&stream_send)), &mut now);
        assert!(dup_msgs.iter().any(|msg| {
            StreamRcvEnd::decode(decode_express_from_mac(msg)).unwrap()
                == StreamRcvEnd {
                    serial: 6,
                    stream_id: 27,
                    result: 1,
                }
        }));
        std::thread::sleep(Duration::from_millis(30));
        let _ = channel_pump(None, &mut now);
        assert!(!inbox.join("sunset (1).jpg").exists());

        // 11. Phone sends FileSendComplete -> receiver advances its own sn.
        let complete_pb = FileSendComplete {
            version: 1,
            task_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
        }
        .encode_complete();
        let complete_chunks = ByteStreamChunk::encode_all(1, &complete_pb);
        let ch_msgs = channel_pump(
            Some(&send_express_from_phone(&complete_chunks[0])),
            &mut now,
        );
        assert_eq!(ch_msgs.len(), 1);
        let complete_ack = ByteStreamChunk::decode(decode_express_from_mac(&ch_msgs[0])).unwrap();
        assert_eq!(complete_ack.sn, 7);
        let complete_protocol = FileSendProtocol::decode(&complete_ack.data).unwrap();
        assert_eq!(complete_protocol.msg_type, TYPE_SEND_COMPLETE_RESPONSE);
        let complete_response = FileSendComplete::decode(&complete_protocol.data).unwrap();
        assert_eq!(complete_response.version, 1);
        assert_eq!(complete_response.task_id, "");

        // 12. Verify saved file content on disk matches byte-for-byte!
        let saved = inbox.join("sunset.jpg");
        assert_eq!(std::fs::read(&saved).unwrap(), file_bytes);
        let _ = std::fs::remove_dir_all(&inbox);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn handles_seq2_offer_and_cached_credential_fallback_for_file_transfer() {
        let inbox = std::env::temp_dir().join(format!("mcl-seq2-recv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&inbox);
        std::fs::create_dir_all(&inbox).unwrap();

        let mac_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        mac_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let phone_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        phone_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let phone_addr = phone_sock.local_addr().unwrap();

        let mut link = Link {
            endpoint: Endpoint::new(),
            remote: phone_addr,
            peer_did: "12345678".to_owned(),
            peer_account_hash: "0000".to_owned(),
            last_seen: Instant::now(),
            keepalive_enabled: false,
            last_ping: Instant::now(),
            offer: OfferStage::Idle,
            outbound_mesh: None,
            outbound_synergy: None,
            next_local_seq: 1,
            channel_sockets: Vec::new(),
            mesh: None,
            mesh_disconnected: false,
        };

        let mut phone_ep = Endpoint::new();
        let trust_state = TrustRuntimeState::new("TESTMAC2".to_owned(), String::new());
        let mut buf = [0_u8; 4096];
        let mut now = 20_u32;

        let mut pump = |payload: &[u8], now: &mut u32| -> Vec<Message> {
            *now += 10;
            let mut notif_state = NotificationRuntimeState::new(false, notification_config_path());
            let ctx = InboundContext {
                socket: &mac_sock,
                now: *now,
                local_name: "Mac",
                offer_mode: OfferMode::ReceiveFiles,
                inbox_dir: &inbox,
                synergy_staging_dir: None,
                auto_accept: true,
                identity_bundle: None,
                trust_state: &trust_state,
                on_event: None,
            };
            for dgram in phone_ep.send_datagrams(payload, *now).unwrap() {
                for msg in link.endpoint.receive(&dgram, *now).unwrap() {
                    link.handle_message::<SystemPasteboard>(&msg, &ctx, &mut notif_state, None)
                        .unwrap();
                }
            }
            let mut replies = Vec::new();
            while let Ok((n, _)) = phone_sock.recv_from(&mut buf) {
                replies.extend(phone_ep.receive(&buf[..n], *now).unwrap());
            }
            replies
        };

        let wrap_cat_body = |seq: u64, tx_id: u64, five: &[u8]| -> Vec<u8> {
            let mut body = mc_proto::pb::Encoder::new();
            body.varint(1, seq)
                .varint(2, 1)
                .varint(3, tx_id)
                .bytes(5, five);
            let mut first = mc_proto::pb::Encoder::new();
            first.bytes(1, body.as_slice());
            let mut outer = mc_proto::pb::Encoder::new();
            outer.bytes(2, first.as_slice());
            let outer = outer.into_vec();
            let mut msg = vec![announce::KIND, announce::VERSION];
            let total = 4 + outer.len();
            msg.extend_from_slice(&u16::try_from(total).unwrap_or(u16::MAX).to_be_bytes());
            msg.extend_from_slice(&outer);
            msg
        };

        // Offer with sequence = 2 (e.g. after 00150323 mesh occupied seq = 1).
        let tx = 98_765_432_u64;
        let offer_seq2 = {
            let mut service = mc_proto::pb::Encoder::new();
            service
                .varint(1, 15_000)
                .varint(2, announce::TRUST_LEVEL_EVERY_ONE)
                .varint(3, 35)
                .text(4, "com.xiaomi.hyperConnect:miLyraShareTransfer");
            let mut five = mc_proto::pb::Encoder::new();
            five.varint(1, 5).bytes(6, service.as_slice());
            wrap_cat_body(2, tx, five.as_slice())
        };
        let replies = pump(&offer_seq2, &mut now);
        assert_eq!(Announcement::parse(&replies[0].bytes).unwrap().category, 5);

        // Phone first sends a cached-credential category=6 frame without file_auth_request or account_pair.
        let cached_probe = {
            let mut five = mc_proto::pb::Encoder::new();
            five.varint(1, 6);
            wrap_cat_body(2, tx, five.as_slice())
        };
        let replies = pump(&cached_probe, &mut now);
        assert_eq!(
            Announcement::parse(&replies[0].bytes)
                .unwrap()
                .file_auth_response,
            Some(announce::FileAuthResponse::Status(203))
        );

        // Phone proceeds with ECDH key exchange, logical connection, and ACK.
        let phone_key = DeviceKey::generate();
        let phone_random = [0x4b_u8; 32];
        let replies = pump(
            &announce::build_file_key_request(&phone_random, &phone_key.public_point(), tx),
            &mut now,
        );
        let peer_pub = match Announcement::parse(&replies[0].bytes)
            .unwrap()
            .file_auth_response
        {
            Some(announce::FileAuthResponse::Key(k)) => k,
            other => panic!("expected key response, got {other:?}"),
        };
        let key = RecordKey::finish_initiator(&phone_key, &phone_random, &peer_pub).unwrap();

        let port_req = PortRequest {
            peer_channel: 9,
            transport_key: [0x55; 32],
            initiator_random: vec![0x66; 32],
        };
        let logi_req = ConnectionRequest {
            service: "com.xiaomi.hyperConnect:miLyraShareTransfer".to_owned(),
            private_data: port_req.to_user_info(0),
        }
        .encode();
        let _ = pump(
            &announce::wrap_protected(tx, &key.seal(&logi_req).unwrap()),
            &mut now,
        );
        let replies = pump(
            &announce::wrap_protected(tx, &key.seal(&logical::response_ack(0)).unwrap()),
            &mut now,
        );
        let (env, _) = Envelope::parse(&replies[0].bytes).unwrap();
        assert_eq!(
            env.body[0], 2,
            "PortResponse must route back on peer_seq=2, got {}",
            env.body[0]
        );

        // A second offer on the same primary link must immediately advance without dropping.
        let tx2 = tx + 1;
        let offer2 =
            announce::build_service_offer("com.xiaomi.hyperConnect:miLyraShareTransfer", tx2);
        let replies2 = pump(&offer2, &mut now);
        assert_eq!(Announcement::parse(&replies2[0].bytes).unwrap().category, 5);
        assert_eq!(link.channel_sockets.len(), 1);
        assert!(matches!(link.offer, OfferStage::WaitingStatus { .. }));
        let _ = std::fs::remove_dir_all(&inbox);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn receives_file_over_reused_outbound_mesh_physical_link() {
        use mc_identity::account::uid_hash_hex;
        use mc_identity::cloud_cert::{build_ecdsa_p256_csr_der, cert3_subject_cn, der_to_pem};
        use mc_proto::did::DidLong;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::sync::mpsc;

        fn test_bundle(user_id: &str, did_text: &str) -> IdentityCertBundle {
            let key = DeviceKey::generate();
            let did = DidLong::parse(did_text).unwrap();
            let cn = cert3_subject_cn(&did, user_id, 14);
            let der = build_ecdsa_p256_csr_der(&key, &cn).unwrap();
            let cert_pem = der_to_pem(&der, "CERTIFICATE");
            let mut private_key_hex = String::with_capacity(64);
            for b in key.scalar() {
                let _ = write!(&mut private_key_hex, "{b:02x}");
            }
            IdentityCertBundle {
                user_id: user_id.to_owned(),
                uid_hash_hex: uid_hash_hex(user_id),
                did_long: did.to_text(),
                did_short: did.short().to_text(),
                uni_did: "reuse-test-unidid".to_owned(),
                device_type: u32::from(mc_proto::platform::default_lyra_device_type()),
                private_key_hex,
                cert2_pem: cert_pem.clone(),
                cert3_pem: cert_pem,
                enrolled_at_unix: 1_700_000_000,
            }
        }

        let inbox = std::env::temp_dir().join(format!("mcl-mesh-reuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&inbox);
        std::fs::create_dir_all(&inbox).unwrap();

        let mac_bundle = test_bundle("88001122", "53CA9587");
        let phone_bundle = test_bundle("88001122", "9160C327");
        let mac_did = mac_bundle.parsed_did_short().unwrap();

        let mac_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        mac_sock
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let mac_addr = mac_sock.local_addr().unwrap();

        let phone_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        phone_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let phone_addr = phone_sock.local_addr().unwrap();

        let (cmd_tx, cmd_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_mac = Arc::clone(&stop);
        let inbox_mac = inbox.clone();

        let mac_thread = std::thread::spawn(move || {
            let options = ReceiveOptions {
                template: None,
                identity: mac_did,
                name: "MiConnectLite Mac",
                phone: None,
                port: 0,
                duration: Some(Duration::from_secs(15)),
                offer_mode: OfferMode::ReceiveFiles,
                inbox_dir: inbox_mac,
                auto_accept: true,
                clipboard: true,
                external_clipboard: true,
                notification_sync: false,
                discoverable_by_everyone: false,
                identity_bundle: Some(mac_bundle),
            };
            let mut bridge =
                ClipboardBridge::new(mac_did.to_text(), NoopPasteboard::new()).unwrap();
            run_udp_loop_with_clipboard_and_events(
                &mac_sock,
                None,
                &options,
                Some(&mut bridge),
                &stop_mac,
                Some(&cmd_rx),
                None,
            )
            .unwrap()
        });

        // Step 1: Mac initiates outbound 00150323 Mesh on its single UDP socket.
        cmd_tx
            .send(ServiceCommand::ConnectMesh(phone_addr))
            .unwrap();

        let mut phone_ep = Endpoint::new();
        let mut buf = [0_u8; 4096];
        let mut now = 10_u32;

        let mut next_phone_msg = |ep: &mut Endpoint, now: &mut u32| -> Message {
            for _ in 0..100 {
                *now += 5;
                if let Ok((n, _)) = phone_sock.recv_from(&mut buf) {
                    let msgs = ep.receive(&buf[..n], *now).unwrap();
                    send(&phone_sock, mac_addr, ep.flush_datagrams(*now).unwrap()).unwrap();
                    if let Some(first) = msgs.into_iter().next() {
                        return first;
                    }
                }
            }
            panic!("timed out waiting for Mac packet");
        };

        // Phone answers Mac's Hello
        let mac_hello = next_phone_msg(&mut phone_ep, &mut now);
        assert!(Hello::parse(&mac_hello.bytes).is_ok());
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(
                    &HelloRole::Responder
                        .build(
                            phone_bundle.parsed_did_short().unwrap(),
                            "Xiaomi 16",
                            &phone_bundle.uid_hash_hex,
                        )
                        .to_bytes(),
                    now,
                )
                .unwrap(),
        )
        .unwrap();

        // Phone completes 00150323 AccountPairHandshake + Logical + SyncFrame
        let mesh_offer_msg = next_phone_msg(&mut phone_ep, &mut now);
        let mesh_offer = Announcement::parse(&mesh_offer_msg.bytes).unwrap();
        let mesh_tx = mesh_offer.sent_at;
        let uid_feat = mc_identity::account_pair::build_uid_feature(&phone_bundle.user_id);
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(
                    &announce::build_offer_ack_with_trust(
                        mesh_tx,
                        announce::TRUST_LEVEL_SAME_ACCOUNT,
                        Some(&uid_feat),
                    ),
                    now,
                )
                .unwrap(),
        )
        .unwrap();

        let client_notify_msg = next_phone_msg(&mut phone_ep, &mut now);
        let client_notify = Announcement::parse(&client_notify_msg.bytes).unwrap();
        let Some(AccountPairMessage::ClientNotify(client_km)) = client_notify.account_pair else {
            panic!("expected ClientNotify");
        };
        let (responder, server_km, enc_cred) =
            AccountPairResponder::respond_client_notify(&phone_bundle, &client_km).unwrap();
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(
                    &announce::build_account_server_notify(
                        &server_km.random,
                        &server_km.point,
                        &enc_cred,
                        mesh_tx,
                    ),
                    now,
                )
                .unwrap(),
        )
        .unwrap();

        let client_fin_msg = next_phone_msg(&mut phone_ep, &mut now);
        let client_fin = Announcement::parse(&client_fin_msg.bytes).unwrap();
        let Some(AccountPairMessage::ClientFinished { encrypted_cred, .. }) =
            client_fin.account_pair
        else {
            panic!("expected ClientFinished");
        };
        let (proof, mesh_key, _) = responder.finish_client_finished(&encrypted_cred).unwrap();
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(
                    &announce::build_account_server_finished(&proof, mesh_tx),
                    now,
                )
                .unwrap(),
        )
        .unwrap();

        let logi_req_msg = next_phone_msg(&mut phone_ep, &mut now);
        let logi_req_ann = Announcement::parse(&logi_req_msg.bytes).unwrap();
        let _ = mesh_key
            .open(logi_req_ann.protected_body.as_deref().unwrap())
            .unwrap();
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(
                    &announce::wrap_protected(
                        mesh_tx,
                        &mesh_key
                            .seal(&logical::connection_response(0, &[]))
                            .unwrap(),
                    ),
                    now,
                )
                .unwrap(),
        )
        .unwrap();

        let _logi_ack = next_phone_msg(&mut phone_ep, &mut now);
        // Every platform retires a stale cached device entry first, then
        // registers 14.
        let offline_msg = next_phone_msg(&mut phone_ep, &mut now);
        assert_eq!(offline_msg.kind, Some(KIND_ENCRYPTED));
        let (offline_env, _) = Envelope::parse(&offline_msg.bytes).unwrap();
        let offline_plain =
            crate::native_send::decode_kind41_payload(&mesh_key, &offline_env.body).unwrap();
        assert_eq!(offline_plain[0], 0);
        let offline_outer = mc_proto::pb::decode(&offline_plain[1..]).unwrap();
        assert_eq!(
            mc_proto::pb::varint(&offline_outer, 1),
            Some(3),
            "expected ChangeNotifyFrame(DEVICE_OFFLINE) before SyncFrame"
        );
        let sync_frame_msg = next_phone_msg(&mut phone_ep, &mut now);
        assert_eq!(sync_frame_msg.kind, Some(KIND_ENCRYPTED));
        let (sync_env, _) = Envelope::parse(&sync_frame_msg.bytes).unwrap();
        let sync_plain =
            crate::native_send::decode_kind41_payload(&mesh_key, &sync_env.body).unwrap();
        assert_eq!(sync_plain[0], 0);
        let sync_outer = mc_proto::pb::decode(&sync_plain[1..]).unwrap();
        assert_eq!(mc_proto::pb::varint(&sync_outer, 1), Some(1));
        let sync_inner =
            mc_proto::pb::decode(mc_proto::pb::bytes(&sync_outer, 5).unwrap()).unwrap();
        let dev_fields =
            mc_proto::pb::decode(mc_proto::pb::bytes(&sync_inner, 2).unwrap()).unwrap();
        assert_eq!(
            mc_proto::pb::varint(&dev_fields, 2),
            Some(u64::from(mc_proto::platform::lyra_device_type()))
        );

        // Step 2: Phone REUSES this exact physical connection (no new Hello!) to offer miLyraShareTransfer!
        let file_tx = 555_666_777_u64;
        let file_offer =
            announce::build_service_offer("com.xiaomi.hyperConnect:miLyraShareTransfer", file_tx);
        send(
            &phone_sock,
            mac_addr,
            phone_ep.send_datagrams(&file_offer, now).unwrap(),
        )
        .unwrap();
        let file_offer_ack = next_phone_msg(&mut phone_ep, &mut now);
        assert_eq!(
            Announcement::parse(&file_offer_ack.bytes).unwrap().category,
            5
        );

        let file_key = DeviceKey::generate();
        let file_random = [0x77_u8; 32];
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(
                    &announce::build_file_key_request(
                        &file_random,
                        &file_key.public_point(),
                        file_tx,
                    ),
                    now,
                )
                .unwrap(),
        )
        .unwrap();
        let key_resp = Announcement::parse(&next_phone_msg(&mut phone_ep, &mut now).bytes).unwrap();
        let Some(announce::FileAuthResponse::Key(peer_pub)) = key_resp.file_auth_response else {
            panic!("expected file key response");
        };
        let file_record_key =
            RecordKey::finish_initiator(&file_key, &file_random, &peer_pub).unwrap();

        let port_req = PortRequest {
            peer_channel: 11,
            transport_key: [0x3b; 32],
            initiator_random: vec![0x4c; 32],
        };
        let req_bytes = ConnectionRequest {
            service: "com.xiaomi.hyperConnect:miLyraShareTransfer".to_owned(),
            private_data: port_req.to_user_info(0),
        }
        .encode();
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(
                    &announce::wrap_protected(file_tx, &file_record_key.seal(&req_bytes).unwrap()),
                    now,
                )
                .unwrap(),
        )
        .unwrap();
        let _logi_resp = next_phone_msg(&mut phone_ep, &mut now);
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(
                    &announce::wrap_protected(
                        file_tx,
                        &file_record_key.seal(&logical::response_ack(0)).unwrap(),
                    ),
                    now,
                )
                .unwrap(),
        )
        .unwrap();
        let port_resp_msg = next_phone_msg(&mut phone_ep, &mut now);
        assert_eq!(port_resp_msg.kind, Some(KIND_ENCRYPTED));

        stop.store(true, Ordering::Relaxed);
        let summary = mac_thread.join().unwrap();
        assert_eq!(summary.greeted, 0);
        assert!(summary.control >= 3);
        let _ = std::fs::remove_dir_all(&inbox);
    }

    #[test]
    fn notification_batches_merge_recent_and_count_each_confirmation_once() {
        let cfg = NotificationSubscriptionConfig::from_json_str(
            r#"{"include_recent_apps":true,"apps":[{"package":"app.0"},{"package":"system.app"},"invalid pkg"]}"#,
        )
        .unwrap();
        let recent = (0..NOTIFICATION_BATCH).map(|i| format!("app.{i}"));
        let packages = cfg.merged_packages(recent);
        assert_eq!(packages.len(), NOTIFICATION_BATCH + 1);
        let mut sub = Subscription {
            packages,
            ..Subscription::default()
        };
        let result = |name: &str| AppSubscriptionResult {
            package_name: name.to_owned(),
            result_code: 1,
            reason: String::new(),
        };
        let mut first: Vec<_> = sub.current().iter().map(|name| result(name)).collect();
        first.push(first[0].clone());
        first[1].result_code = -20001;
        assert_eq!(
            sub.acknowledge(1, &first),
            Some(NotificationSyncState::Subscribing)
        );
        assert_eq!(sub.acknowledge(1, &first), None);
        assert_eq!(sub.current(), &[format!("app.{}", NOTIFICATION_BATCH - 1)]);
        assert_eq!(
            sub.acknowledge(1, &[result(&format!("app.{}", NOTIFICATION_BATCH - 1))]),
            Some(NotificationSyncState::Active {
                subscribed_count: NOTIFICATION_BATCH
            })
        );
        assert_eq!(sub.current(), Vec::<String>::new());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn outbound_mesh_subscribes_and_receives_lockscreen_notification() {
        use mc_core::notification::{PhoneNotification, encode_notification_post};
        use mc_identity::account::uid_hash_hex;
        use mc_identity::cloud_cert::{
            IdentityCertBundle, build_ecdsa_p256_csr_der, cert3_subject_cn, der_to_pem,
        };
        use mc_proto::did::DidLong;
        use std::sync::{Arc, Mutex, atomic::AtomicBool, mpsc};

        fn test_bundle(user_id: &str, did_text: &str) -> IdentityCertBundle {
            let key = DeviceKey::generate();
            let did = DidLong::parse(did_text).unwrap();
            let cn = if did_text == "PhnNotif" {
                use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
                use sha2::{Digest as _, Sha256};
                let subject = URL_SAFE_NO_PAD.encode([42; 32]);
                let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(format!("{subject}{user_id}")));
                format!("lyra.{hash}.{subject}.1")
            } else {
                cert3_subject_cn(&did, user_id, 14)
            };
            let der = build_ecdsa_p256_csr_der(&key, &cn).unwrap();
            let cert_pem = der_to_pem(&der, "CERTIFICATE");
            let mut private_key_hex = String::with_capacity(64);
            for b in key.scalar() {
                let _ = write!(&mut private_key_hex, "{b:02x}");
            }
            IdentityCertBundle {
                user_id: user_id.to_owned(),
                uid_hash_hex: uid_hash_hex(user_id),
                did_long: did.to_text(),
                did_short: did.short().to_text(),
                uni_did: "notif-test-unidid".to_owned(),
                device_type: u32::from(mc_proto::platform::default_lyra_device_type()),
                private_key_hex,
                cert2_pem: cert_pem.clone(),
                cert3_pem: cert_pem,
                enrolled_at_unix: 1_700_000_000,
            }
        }

        let mac_bundle = test_bundle("100001", "MacNotif");
        let phone_bundle = test_bundle("100001", "PhnNotif");
        let mac_did = DidShort::parse(&mac_bundle.did_short).unwrap();
        let phone_did = DidShort::parse(&phone_bundle.did_short).unwrap();

        let mac_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        mac_sock
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let phone_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        phone_sock
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let phone_addr = phone_sock.local_addr().unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_mac = Arc::clone(&stop);
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let events: Arc<Mutex<Vec<crate::NativeEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_mac = Arc::clone(&events);

        let temp_cfg_dir =
            std::env::temp_dir().join(format!("mcl-notif-loop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_cfg_dir);
        std::fs::create_dir_all(&temp_cfg_dir).unwrap();
        let temp_cfg_path = temp_cfg_dir.join(NOTIFICATION_CONFIG_FILENAME);
        std::fs::write(
            &temp_cfg_path,
            r#"{"auto_copy_verify_code":true,"include_recent_apps":false,"apps":["com.tencent.mm","com.android.mms"]}"#,
        )
        .unwrap();
        let cfg_path_mac = temp_cfg_path.clone();

        let mac_thread = std::thread::spawn(move || {
            let options = ReceiveOptions {
                template: None,
                identity: mac_did,
                name: "Test Computer",
                phone: None,
                port: 0,
                duration: Some(Duration::from_secs(12)),
                offer_mode: OfferMode::ReceiveFiles,
                inbox_dir: std::env::temp_dir(),
                auto_accept: true,
                clipboard: false,
                external_clipboard: false,
                notification_sync: true,
                discoverable_by_everyone: false,
                identity_bundle: Some(mac_bundle),
            };

            let cb = move |ev: crate::NativeEvent| {
                events_mac.lock().unwrap().push(ev);
            };
            run_receiver(
                &mac_sock,
                None,
                &options,
                None::<&mut ClipboardBridge<NoopPasteboard>>,
                &stop_mac,
                Some(&cmd_rx),
                Some(&cb),
                &cfg_path_mac,
                query_notification_apps,
            )
            .unwrap()
        });

        cmd_tx
            .send(ServiceCommand::ConnectMesh(phone_addr))
            .unwrap();

        let mut phone_ep = Endpoint::new();
        let mut buf = [0_u8; 4096];
        let mut now = 10_u32;
        let mut pending: std::collections::VecDeque<Message> = std::collections::VecDeque::new();

        // 1. Hello from Mac -> Reply Hello from Phone.
        let hello_deadline = Instant::now() + Duration::from_secs(5);
        let (n, mac_addr) = loop {
            assert!(
                Instant::now() < hello_deadline,
                "timed out waiting for Mac Hello"
            );
            match phone_sock.recv_from(&mut buf) {
                Ok(v) => break v,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    now += 20;
                }
                Err(e) => panic!("{e}"),
            }
        };
        let hello_msgs = phone_ep.receive(&buf[..n], now).unwrap();
        assert!(hello_msgs.iter().any(|m| Hello::parse(&m.bytes).is_ok()));
        let hello_resp =
            HelloRole::Responder.build(phone_did, "Xiaomi 16", &phone_bundle.uid_hash_hex);
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(&hello_resp.to_bytes(), now)
                .unwrap(),
        )
        .unwrap();

        let mut next_msg = |ep: &mut Endpoint, clock: &mut u32| -> Message {
            if let Some(queued) = pending.pop_front() {
                return queued;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                *clock += 10;
                let _ = send(&phone_sock, mac_addr, ep.flush_datagrams(*clock).unwrap());
                match phone_sock.recv_from(&mut buf) {
                    Ok((len, _)) => {
                        let msgs = ep.receive(&buf[..len], *clock).unwrap();
                        let _ = send(&phone_sock, mac_addr, ep.flush_datagrams(*clock).unwrap());
                        for m in msgs {
                            if m.keepalive_body().is_none() {
                                pending.push_back(m);
                            }
                        }
                        if let Some(queued) = pending.pop_front() {
                            return queued;
                        }
                    }
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                    Err(e) => panic!("{e}"),
                }
            }
            panic!("timed out waiting for Mac packet");
        };

        // 2. 00150323 same-account mutual auth & logical connection.
        let offer_msg = next_msg(&mut phone_ep, &mut now);
        let offer = Announcement::parse(&offer_msg.bytes).unwrap();
        let tx = offer.sent_at;
        let uid_feat = mc_identity::account_pair::build_uid_feature(&phone_bundle.user_id);
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(
                    &announce::build_offer_ack_with_trust(
                        tx,
                        announce::TRUST_LEVEL_SAME_ACCOUNT,
                        Some(&uid_feat),
                    ),
                    now,
                )
                .unwrap(),
        )
        .unwrap();
        let cn_msg = next_msg(&mut phone_ep, &mut now);
        let cn = Announcement::parse(&cn_msg.bytes).unwrap();
        let Some(AccountPairMessage::ClientNotify(km)) = cn.account_pair else {
            panic!("expected ClientNotify");
        };
        let (responder, srv_km, enc_cred) =
            AccountPairResponder::respond_client_notify(&phone_bundle, &km).unwrap();
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(
                    &announce::build_account_server_notify(
                        &srv_km.random,
                        &srv_km.point,
                        &enc_cred,
                        tx,
                    ),
                    now,
                )
                .unwrap(),
        )
        .unwrap();
        let finished_msg = next_msg(&mut phone_ep, &mut now);
        let cf = Announcement::parse(&finished_msg.bytes).unwrap();
        let Some(AccountPairMessage::ClientFinished { encrypted_cred, .. }) = cf.account_pair
        else {
            panic!("expected ClientFinished");
        };
        let (proof, record_key, _) = responder.finish_client_finished(&encrypted_cred).unwrap();
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(&announce::build_account_server_finished(&proof, tx), now)
                .unwrap(),
        )
        .unwrap();
        let _logi_req = next_msg(&mut phone_ep, &mut now);
        let resp_ct = record_key
            .seal(&logical::connection_response(0, &[]))
            .unwrap();
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(&announce::wrap_protected(tx, &resp_ct), now)
                .unwrap(),
        )
        .unwrap();
        let _logi_ack = next_msg(&mut phone_ep, &mut now);

        // 3. Receive SyncFrame (verify TYPE_PAD=2 & NotificationTrans) and reply ReplySyncFrame.
        // Every platform retires any cached device entry first; notification
        // sync still advertises TYPE_PAD so the phone routes notifications over LAN.
        let offline_msg = next_msg(&mut phone_ep, &mut now);
        assert_eq!(offline_msg.kind, Some(KIND_ENCRYPTED));
        let (offline_env, _) = Envelope::parse(&offline_msg.bytes).unwrap();
        let offline_plain =
            crate::native_send::decode_kind41_payload(&record_key, &offline_env.body).unwrap();
        assert_eq!(offline_plain[0], 0);
        let offline_outer = mc_proto::pb::decode(&offline_plain[1..]).unwrap();
        assert_eq!(
            mc_proto::pb::varint(&offline_outer, 1),
            Some(3),
            "expected ChangeNotifyFrame(DEVICE_OFFLINE) before SyncFrame"
        );
        let sync_msg = next_msg(&mut phone_ep, &mut now);
        assert_eq!(sync_msg.kind, Some(KIND_ENCRYPTED));
        let (sync_env, _) = Envelope::parse(&sync_msg.bytes).unwrap();
        let sync_plain =
            crate::native_send::decode_kind41_payload(&record_key, &sync_env.body).unwrap();
        assert_eq!(sync_plain[0], 0);
        let sync_outer = mc_proto::pb::decode(&sync_plain[1..]).unwrap();
        let sync_inner =
            mc_proto::pb::decode(mc_proto::pb::bytes(&sync_outer, 5).unwrap()).unwrap();
        let dev_fields =
            mc_proto::pb::decode(mc_proto::pb::bytes(&sync_inner, 2).unwrap()).unwrap();
        assert_eq!(
            mc_proto::pb::varint(&dev_fields, 2),
            Some(u64::from(mc_proto::discovery::TYPE_PAD))
        );
        // A phone SyncFrame arriving on the live mesh must get one direct
        // ReplySyncFrame. Sending DEVICE_OFFLINE before every reply made the
        // phone drop the registration and abandon in-flight shares.
        let phone_sync = crate::native_send::build_mesh_sync_frame_with_options(
            "Xiaomi 16",
            &phone_bundle,
            false,
        );
        let mut phone_sync_body = vec![1, 1];
        phone_sync_body.extend_from_slice(&record_key.seal(&phone_sync).unwrap());
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(
                    &Envelope::new(KIND_ENCRYPTED, phone_sync_body).to_vec(),
                    now,
                )
                .unwrap(),
        )
        .unwrap();
        let reply_msg = next_msg(&mut phone_ep, &mut now);
        assert_eq!(reply_msg.kind, Some(KIND_ENCRYPTED));
        let (reply_env, _) = Envelope::parse(&reply_msg.bytes).unwrap();
        let reply_plain =
            crate::native_send::decode_kind41_payload(&record_key, &reply_env.body).unwrap();
        assert_eq!(reply_plain[0], 0);
        let reply_outer = mc_proto::pb::decode(&reply_plain[1..]).unwrap();
        assert_eq!(
            mc_proto::pb::varint(&reply_outer, 1),
            Some(2),
            "the first reply must be ReplySyncFrame, not DEVICE_OFFLINE"
        );
        let reply_inner =
            mc_proto::pb::decode(mc_proto::pb::bytes(&reply_outer, 6).unwrap()).unwrap();
        let reply_dev =
            mc_proto::pb::decode(mc_proto::pb::bytes(&reply_inner, 3).unwrap()).unwrap();
        assert_eq!(
            mc_proto::pb::varint(&reply_dev, 2),
            Some(u64::from(mc_proto::discovery::TYPE_PAD)),
            "mirror/reply frames must not overwrite the live TYPE_PAD notification identity"
        );
        let reply_sync =
            crate::native_send::build_mesh_reply_sync_frame("Xiaomi 16", &phone_bundle);
        let mut reply_body = vec![1, 1];
        reply_body.extend_from_slice(&record_key.seal(&reply_sync).unwrap());
        send(
            &phone_sock,
            mac_addr,
            phone_ep
                .send_datagrams(&Envelope::new(KIND_ENCRYPTED, reply_body).to_vec(), now)
                .unwrap(),
        )
        .unwrap();

        // 4. Receive Mac's `notifi_trans` `sub` request and reply `sub_callback` code=1.
        let sub_msg = next_msg(&mut phone_ep, &mut now);
        assert_eq!(sub_msg.kind, Some(KIND_ENCRYPTED));
        let (sub_env, _) = Envelope::parse(&sub_msg.bytes).unwrap();
        let sub_plain =
            crate::native_send::decode_kind41_payload(&record_key, &sub_env.body).unwrap();
        let items = decode_topics(&sub_plain).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].topic_name, TOPIC_NOTIFI_TRANS);
        let sub_json: serde_json::Value = serde_json::from_slice(&items[0].extend).unwrap();
        assert_eq!(sub_json["className"], "noti_trans");
        assert_eq!(sub_json["methodName"], "sub");
        assert_eq!(
            sub_json["data"]["app_list"][0]["packageName"],
            "com.tencent.mm"
        );
        assert_eq!(
            sub_json["data"]["app_list"][1]["packageName"],
            "com.android.mms"
        );
        let route = format!("\x08{}\x01\x08{}", mac_did.to_text(), phone_did.to_text());
        assert!(
            sub_plain
                .windows(route.len())
                .any(|w| w == route.as_bytes())
        );

        let sub_cb = br#"{"className":"sub_callback","methodName":"sub_callback","data":{"code":1,"result":[{"appInfo":{"packageName":"com.tencent.mm"},"resultCode":1,"reason":""},{"appInfo":{"packageName":"com.android.mms"},"resultCode":1,"reason":""}]}}"#;
        let pending =
            br#"{"className":"sub_callback","methodName":"sub_callback","data":{"code":-2}}"#;
        let query_cb = br#"{"className":"query_callback","methodName":"query_callback","data":{"code":1,"result":[{"packageName":"com.tencent.mm"},{"packageName":"com.android.mms"},{"packageName":"com.omarea.vtools"}]}}"#;

        let send_topic = |phone_ep: &mut Endpoint, seq: u8, payload: &[u8], now: u32| {
            let post_payload = mc_proto::message_center::encode_dynamic_topic(
                TOPIC_NOTIFI_TRANS,
                seq,
                &[0x00],
                payload,
            );
            let mut post_body = vec![1, 1];
            post_body.extend_from_slice(&record_key.seal(&post_payload).unwrap());
            send(
                &phone_sock,
                mac_addr,
                phone_ep
                    .send_datagrams(&Envelope::new(KIND_ENCRYPTED, post_body).to_vec(), now)
                    .unwrap(),
            )
            .unwrap();
        };

        // 5. Push a lock-screen notification (twice to verify deduplication), an unlisted app, plus an SMS OTP.
        let mut post = PhoneNotification {
            message_number: 1,
            sender_device_id: phone_bundle.did_short.clone(),
            target_device_id: mac_did.to_text(),
            package_name: "com.tencent.mm".into(),
            notification_id: 77,
            device_name: "Xiaomi 16".into(),
            notification_key: "0|com.tencent.mm|77|null|1000".into(),
            category: Some("msg".into()),
            title: "Alice".into(),
            content: "锁屏消息测试".into(),
            timestamp: 1_797_152_165_181,
            verify_code: None,
            focus_param: None,
        };
        let valid = encode_notification_post(&post);
        post.title = "before approval".into();
        let before_approval = encode_notification_post(&post);
        post.sender_device_id = "FFFFFFFF".into();
        post.title = "wrong sender".into();
        let wrong_sender = encode_notification_post(&post);
        post.sender_device_id = phone_did.to_text();
        post.package_name = "org.example.unlisted".into();
        post.title = "Other app".into();
        let other_package = encode_notification_post(&post);
        post.package_name = "com.android.mms".into();
        post.notification_key = "0|com.android.mms|78|null|1000".into();
        post.title = "【支付宝】".into();
        post.content = "您的验证码是 654321，5分钟内有效。".into();
        let sms_otp = encode_notification_post(&post);

        // First trigger awaiting permission (-2), confirm pre-approval drop, then approve sub.
        send_topic(&mut phone_ep, 1, pending, now);
        send_topic(&mut phone_ep, 2, &before_approval, now);
        send_topic(&mut phone_ep, 3, sub_cb, now);

        // Mac should query current phone subscriptions to reconcile stale entries.
        let query_msg = next_msg(&mut phone_ep, &mut now);
        assert_eq!(query_msg.kind, Some(KIND_ENCRYPTED));
        let (query_env, _) = Envelope::parse(&query_msg.bytes).unwrap();
        let query_plain =
            crate::native_send::decode_kind41_payload(&record_key, &query_env.body).unwrap();
        let query_items = decode_topics(&query_plain).unwrap();
        assert_eq!(query_items.len(), 1);
        assert_eq!(query_items[0].topic_name, TOPIC_NOTIFI_TRANS);
        let query_json: serde_json::Value = serde_json::from_slice(&query_items[0].extend).unwrap();
        assert_eq!(query_json["className"], "noti_trans");
        assert_eq!(query_json["methodName"], "query");

        // Phone reports a stale previously-subscribed app (`com.omarea.vtools`).
        send_topic(&mut phone_ep, 4, query_cb, now);
        let unsub_stale_msg = next_msg(&mut phone_ep, &mut now);
        let (unsub_stale_env, _) = Envelope::parse(&unsub_stale_msg.bytes).unwrap();
        let unsub_stale_plain =
            crate::native_send::decode_kind41_payload(&record_key, &unsub_stale_env.body).unwrap();
        let unsub_stale_items = decode_topics(&unsub_stale_plain).unwrap();
        let unsub_stale_json: serde_json::Value =
            serde_json::from_slice(&unsub_stale_items[0].extend).unwrap();
        assert_eq!(unsub_stale_json["methodName"], "un_sub");
        assert_eq!(
            unsub_stale_json["data"]["app_list"],
            serde_json::json!([{"packageName": "com.omarea.vtools"}])
        );

        // Push wrong-sender, unlisted app, duplicate WeChat, and SMS OTP.
        for (seq, payload) in [
            (5, wrong_sender.as_slice()),
            (6, other_package.as_slice()),
            (7, valid.as_slice()),
            (8, valid.as_slice()),
            (9, sms_otp.as_slice()),
        ] {
            send_topic(&mut phone_ep, seq, payload, now);
        }

        // Mac should drop `org.example.unlisted` locally AND send a reactive `un_sub`.
        let reactive_unsub_msg = next_msg(&mut phone_ep, &mut now);
        let (reactive_env, _) = Envelope::parse(&reactive_unsub_msg.bytes).unwrap();
        let reactive_plain =
            crate::native_send::decode_kind41_payload(&record_key, &reactive_env.body).unwrap();
        let reactive_items = decode_topics(&reactive_plain).unwrap();
        let reactive_json: serde_json::Value =
            serde_json::from_slice(&reactive_items[0].extend).unwrap();
        assert_eq!(reactive_json["methodName"], "un_sub");
        assert_eq!(
            reactive_json["data"]["app_list"],
            serde_json::json!([{"packageName": "org.example.unlisted"}])
        );

        // Wait until Mac records the SMS verification code notification event.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            now += 20;
            let _ = send(
                &phone_sock,
                mac_addr,
                phone_ep.flush_datagrams(now).unwrap(),
            );
            if events.lock().unwrap().iter().any(|ev| {
                matches!(
                    ev,
                    crate::NativeEvent::PhoneNotificationReceived {
                        package_name,
                        app_name,
                        verify_code,
                        ..
                    } if package_name == "com.android.mms"
                        && app_name == "短信"
                        && verify_code.as_deref() == Some("654321")
                )
            }) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        stop.store(true, Ordering::Relaxed);
        let _ = mac_thread.join().unwrap();
        let _ = std::fs::remove_dir_all(&temp_cfg_dir);

        let captured = events.lock().unwrap();
        let notif_events: Vec<_> = captured
            .iter()
            .filter(|ev| matches!(ev, crate::NativeEvent::PhoneNotificationReceived { .. }))
            .collect();
        assert!(captured.iter().any(|ev| matches!(ev,
            crate::NativeEvent::NotificationSyncStateChanged {state, ..} if state == "awaiting_phone_permission"
        )));
        assert_eq!(
            notif_events.len(),
            2,
            "expected only subscribed wechat and sms otp without unlisted or duplicates"
        );
        assert!(
            matches!(notif_events[0], crate::NativeEvent::PhoneNotificationReceived {peer_did, app_name, title, ..} if peer_did == &phone_did.to_text() && app_name == "微信" && title == "Alice")
        );
        assert!(
            matches!(notif_events[1], crate::NativeEvent::PhoneNotificationReceived {app_name, verify_code, ..} if app_name == "短信" && verify_code.as_deref() == Some("654321"))
        );
        assert!(captured.iter().any(|ev| {
            matches!(
                ev,
                crate::NativeEvent::NotificationSyncStateChanged {
                    state,
                    subscribed_count: 2,
                    ..
                } if state == "active"
            )
        }));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn synergy_channel_streams_multi_chunk_file_over_loopback_udp() {
        let temp_root = std::env::temp_dir().join(format!(
            "mcl-synergy-loopback-{}-{}",
            std::process::id(),
            crate::now_millis()
        ));
        let inbox_dir = temp_root.join("inbox");
        std::fs::create_dir_all(&inbox_dir).unwrap();
        let src_path = temp_root.join("sample_photo.jpg");
        let payload: Vec<u8> = (0..150_000_u32)
            .map(|i| u8::try_from((i.wrapping_mul(31) ^ (i >> 5)) & 0xff).unwrap())
            .collect();
        std::fs::write(&src_path, &payload).unwrap();

        let transport_key_bytes = [0x5a_u8; 32];
        let server_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        server_sock.set_nonblocking(true).unwrap();
        let server_port = server_sock.local_addr().unwrap().port();
        let mut ch = ChannelSocket {
            socket: server_sock,
            endpoint: Endpoint::new(),
            transport_key: RecordKey::new(&transport_key_bytes),
            remote: None,
            service_kind: ServiceKind::Synergy,
            logical_tx: 0,
            local_seq: 0,
            peer_seq: 0,
            negotiated: false,
            pending_handshake_at: None,
            peer_mtu: usize::try_from(DEFAULT_CHANNEL_MTU).unwrap_or(65_280),
            file_policy: IncomingFilePolicy::Disabled,
            pending_file_offer: None,
            inbox_dir: inbox_dir.clone(),
            reassembler: FragmentReassembler::new(),
            byte_stream: ByteStreamReassembler::new(),
            next_control_serial: 0,
            express_server: None,
            received_files: Vec::new(),
            completed_tasks: 0,
            transfer_manifest: None,
            active_transfer_streams: HashMap::new(),
            completed_transfer_streams: HashMap::new(),
            trust_session: None,
            hardware_inbox: std::collections::VecDeque::new(),
            synergy_incoming: HashMap::new(),
            synergy_events: std::collections::VecDeque::new(),
        };

        let (sent_tx, sent_rx) = std::sync::mpsc::channel();
        let src_clone = src_path.clone();
        let sender = std::thread::spawn(move || {
            crate::native_send::stream_synergy_files_on_channel(
                IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                server_port,
                PROBE_CHANNEL_ID,
                transport_key_bytes,
                7788,
                &[src_clone],
                |ev| {
                    let _ = sent_tx.send(ev);
                },
            );
        });

        let started = Instant::now();
        let deadline = started + Duration::from_secs(10);
        let mut trust_state = TrustRuntimeState::new("TESTMAC9".to_owned(), String::new());
        let dummy_remote: SocketAddr = "127.0.0.1:9999".parse().unwrap();
        let mut received_event = None;
        while Instant::now() < deadline {
            let now = crate::link_tick(started);
            let _ = ch
                .poll::<NoopPasteboard>(
                    dummy_remote,
                    IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    "PEER1234",
                    now,
                    &mut trust_state,
                    None,
                    None,
                )
                .unwrap();
            if let Some(ev) = ch.synergy_events.pop_front() {
                received_event = Some(ev);
                // Pump a few extra ticks so the Succeeded ACK reaches the sender.
                for _ in 0..10 {
                    std::thread::sleep(Duration::from_millis(10));
                    let _ = ch.poll::<NoopPasteboard>(
                        dummy_remote,
                        IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                        "PEER1234",
                        crate::link_tick(started),
                        &mut trust_state,
                        None,
                        None,
                    );
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        sender.join().unwrap();
        let sent_event = sent_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            sent_event,
            SynergyEvent::FileSent {
                session_id: 7788,
                filename: "sample_photo.jpg".to_owned(),
                bytes: 150_000,
            }
        );
        match received_event {
            Some(SynergyEvent::FileReceived {
                session_id,
                filename,
                path,
                bytes,
            }) => {
                assert_eq!(session_id, 7788);
                assert_eq!(filename, "sample_photo.jpg");
                assert_eq!(bytes, 150_000);
                assert_eq!(std::fs::read(&path).unwrap(), payload);
            }
            other => panic!("expected FileReceived, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    fn test_file_transfer_channel(
        socket: UdpSocket,
        inbox_dir: PathBuf,
        server: ExpressDataServer,
    ) -> ChannelSocket {
        ChannelSocket {
            socket,
            endpoint: Endpoint::new(),
            transport_key: RecordKey::new(&[0x11; 32]),
            remote: None,
            service_kind: ServiceKind::FileTransfer,
            logical_tx: 0,
            local_seq: 0,
            peer_seq: 0,
            negotiated: true,
            pending_handshake_at: None,
            peer_mtu: usize::try_from(DEFAULT_CHANNEL_MTU).unwrap_or(65_280),
            file_policy: IncomingFilePolicy::AutoAccept,
            pending_file_offer: None,
            inbox_dir,
            reassembler: FragmentReassembler::new(),
            byte_stream: ByteStreamReassembler::new(),
            next_control_serial: 0,
            express_server: Some(server),
            received_files: Vec::new(),
            completed_tasks: 0,
            transfer_manifest: None,
            active_transfer_streams: HashMap::new(),
            completed_transfer_streams: HashMap::new(),
            trust_session: None,
            hardware_inbox: std::collections::VecDeque::new(),
            synergy_incoming: HashMap::new(),
            synergy_events: std::collections::VecDeque::new(),
        }
    }

    #[test]
    fn set_inbox_dir_updates_runtime_path_and_active_file_transfer_channel() {
        let root = std::env::temp_dir().join(format!(
            "mcl-set-inbox-{}-{}",
            std::process::id(),
            crate::now_millis()
        ));
        let (initial, updated) = (root.join("initial"), root.join("updated"));
        std::fs::create_dir_all(&initial).unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer_addr = socket.local_addr().unwrap();
        let options = ReceiveOptions {
            template: None,
            identity: DidShort::parse("0F1E2D3C").unwrap(),
            name: "test",
            phone: None,
            port: 0,
            duration: None,
            offer_mode: OfferMode::ReceiveFiles,
            inbox_dir: initial.clone(),
            auto_accept: true,
            clipboard: false,
            external_clipboard: false,
            notification_sync: false,
            discoverable_by_everyone: true,
            identity_bundle: None,
        };
        let key = generate_transfer_key().unwrap();
        let server = ExpressDataServer::start("127.0.0.1:0", &key, initial.clone()).unwrap();
        let ch_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        ch_sock.set_nonblocking(true).unwrap();
        let mut links = HashMap::from([(
            peer_addr,
            Link {
                endpoint: Endpoint::new(),
                remote: peer_addr,
                peer_did: "BA1BB132".to_owned(),
                peer_account_hash: "0000".to_owned(),
                last_seen: Instant::now(),
                keepalive_enabled: false,
                last_ping: Instant::now(),
                offer: OfferStage::Idle,
                outbound_mesh: None,
                outbound_synergy: None,
                next_local_seq: 1,
                channel_sockets: vec![test_file_transfer_channel(ch_sock, initial.clone(), server)],
                mesh: None,
                mesh_disconnected: false,
            },
        )]);
        let mut active_inbox = initial;
        let mut require_approval = false;
        let mut trust_state = TrustRuntimeState::new("0F1E2D3C".to_owned(), String::new());
        let mut notif_state = NotificationRuntimeState::new(false, root.join("notif.json"));

        process_command::<NoopPasteboard>(
            ServiceCommand::SetInboxDir(updated.clone()),
            &socket,
            0,
            &options,
            &mut active_inbox,
            &mut require_approval,
            &mut links,
            &mut trust_state,
            &mut notif_state,
            None,
            None,
        );

        assert_eq!(active_inbox, updated);
        assert_eq!(links[&peer_addr].channel_sockets[0].inbox_dir, updated);

        process_command::<NoopPasteboard>(
            ServiceCommand::SetTransferApproval {
                require_approval: true,
            },
            &socket,
            0,
            &options,
            &mut active_inbox,
            &mut require_approval,
            &mut links,
            &mut trust_state,
            &mut notif_state,
            None,
            None,
        );
        assert!(require_approval);
        let ch = &links[&peer_addr].channel_sockets[0];
        assert_eq!(ch.file_policy, IncomingFilePolicy::RequireApproval);
        ch.express_server
            .as_ref()
            .unwrap()
            .start_receive(9, "after-switch.bin")
            .unwrap();
        assert_eq!(std::fs::read_dir(&updated).unwrap().count(), 1);
        drop(links);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn emit_diagnostic_forwards_message_to_event_callback() {
        let seen = std::cell::RefCell::new(Vec::new());
        let cb = |ev: crate::NativeEvent| seen.borrow_mut().push(ev);
        emit_diagnostic(Some(&cb), "clipboard read busy".to_owned());
        let events = seen.into_inner();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            crate::NativeEvent::DiagnosticLog { message } if message == "clipboard read busy"
        ));
    }

    #[test]
    fn same_account_only_rejects_unsolicited_stranger_hello() {
        let server_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        server_sock
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let server_addr = server_sock.local_addr().unwrap();

        let client_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut client_ep = Endpoint::new();
        let hello = HelloRole::Initiator.build(
            DidShort::parse("12345678").unwrap(),
            "Stranger Phone",
            "BEEF",
        );
        for d in client_ep.send_datagrams(&hello.to_bytes(), 1).unwrap() {
            client_sock.send_to(&d, server_addr).unwrap();
        }

        let options = ReceiveOptions {
            template: None,
            identity: DidShort::parse("0F1E2D3C").unwrap(),
            name: "Private Mac",
            phone: None,
            port: 0,
            duration: Some(Duration::from_millis(120)),
            offer_mode: OfferMode::ReceiveFiles,
            inbox_dir: std::env::temp_dir(),
            auto_accept: true,
            clipboard: false,
            external_clipboard: false,
            notification_sync: false,
            discoverable_by_everyone: false,
            identity_bundle: None,
        };
        let stop = std::sync::atomic::AtomicBool::new(false);
        let summary = run_udp_loop_with_clipboard_and_events::<NoopPasteboard>(
            &server_sock,
            None,
            &options,
            None,
            &stop,
            None,
            None,
        )
        .unwrap();
        assert_eq!(summary.greeted, 0);
    }
}
