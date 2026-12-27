//! Independent native Lyra file sender (Mac -> Xiaomi phone / peer).
//!
//! Speaks the full native `miLyraShareTransfer` / `miexpress` initiator
//! protocol over UDP/KCP + P-256 ECDH + secondary UDP/KCP service channel +
//! multi-connection AES-GCM TCP `ExpressDataClient`, without depending on
//! any Xiaomi macOS app or vendor SDK.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::net::{SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::HelloRole;
pub(crate) use crate::mesh_initiator::SERVICE_LYRA_MESH;
use crate::mesh_initiator::{
    AccountPairFlow, AccountPairRejectStage, AccountPairStep, MeshInitiator, MeshInitiatorStep,
};
use mc_clipboard::codec::{
    BroadcastMessage, ClipPacket, MODULE_ID_MESSAGE_CENTER, SERVICE_NAME as SERVICE_CLIPBOARD,
    decode_message_center_clipboard, encode_message_center_clipboard,
};
use mc_clipboard::pasteboard::{Pasteboard, SystemPasteboard};
use mc_clipboard::sync::ClipboardBridge;
use mc_discovery::browser::Browser;
use mc_express::live::{DEFAULT_CHUNK_SIZE, ExpressDataClient};
use mc_identity::account_pair::AccountPairResponder;
use mc_identity::cloud_cert::IdentityCertBundle;
use mc_identity::device_key::DeviceKey;
use mc_identity::logical_crypto::RecordKey;
use mc_identity::socket_crypto::{self, FragmentReassembler};
use mc_proto::announce::{self, AccountPairMessage, Announcement, FileAuthResponse};
use mc_proto::channel::{
    ChannelPayload, DEFAULT_CHANNEL_MTU, PortRequest, PortResponse, STREAM_DATA_CHUNK_LEN,
    SocketNegotiation, SocketNegotiationResponse, StreamEventType, StreamSendMeta,
    USER_INFO_PLATFORM_MACOS, USER_INFO_SYSTEM_DATA,
};
use mc_proto::did::DidShort;
use mc_proto::discovery::TYPE_COMPUTER;
use mc_proto::express_frame::{
    ByteStreamChunk, ByteStreamReassembler, Frame as ExpressFrame, Handshake as ExpressHandshake,
    SELECTOR_BYTE_STREAM, SELECTOR_HANDSHAKE, SELECTOR_STREAM_RCV_BEGIN, SELECTOR_STREAM_RCV_END,
    StreamRcvBegin, StreamRcvEnd, StreamSend,
};
use mc_proto::file_send::{
    FileInfo, FileSendComplete, FileSendProtocol, FileSendRequest, FileSendRequestResponse,
    TYPE_SEND_COMPLETE_RESPONSE, TYPE_SEND_REQUEST_RESPONSE,
};
use mc_proto::hello::Hello;
use mc_proto::logical::{self, ConnectionRequest};
use mc_transport::endpoint::{Endpoint, Message, keepalive_request_counter};
use mc_transport::link::{Envelope, KIND_ENCRYPTED};
use ring::rand::{SecureRandom as _, SystemRandom};

const SERVICE_FILE_TRANSFER_MAC: &str = "com.xiaomi.hyperConnect:miLyraShareTransfer";
const SERVICE_FILE_TRANSFER_PHONE: &str = "com.miui.mishare.connectivity:miLyraShareTransfer";
/// Desktop `UserInfo.platform_type` accepted by `HyperOS` `MiShare` (`checkConfirmValid`).
pub(crate) const USER_INFO_PLATFORM_DESKTOP: u32 = 2;
/// App identifier reported in `UserInfo.appId`.
pub(crate) const USER_INFO_APP_ID: &str = "com.xiaomi.hyperConnect";
const POLL_INTERVAL: Duration = Duration::from_millis(5);
pub(crate) const LOCAL_CHANNEL_ID: u32 = 1;

/// A camera/media handshake was abandoned because its owning window closed.
#[derive(Debug, thiserror::Error)]
#[error("operation cancelled")]
pub(crate) struct OperationCancelled;

fn ensure_not_cancelled(stop: Option<&AtomicBool>) -> Result<(), Box<dyn std::error::Error>> {
    if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(Box::new(OperationCancelled));
    }
    Ok(())
}

/// Configuration for one native Mac -> peer file transfer.
pub struct SendOptions {
    /// Local short device ID.
    pub identity: DidShort,
    /// Display name shown to the receiving device.
    pub name: String,
    /// Target peer UDP address (`ip:port`).
    pub peer: SocketAddr,
    /// Local files to send.
    pub files: Vec<PathBuf>,
    /// Maximum time to wait for peer confirmation and transfer completion.
    pub timeout: Duration,
    /// Optional Xiaomi-signed certificate bundle for same-account `AccountPairHandshake`.
    pub identity_bundle: Option<IdentityCertBundle>,
}

/// Summary of a completed native send operation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SendReport {
    /// Random UUID assigned to this transfer task.
    pub task_id: String,
    /// Number of files accepted and delivered.
    pub files_sent: usize,
    /// Total file payload bytes transmitted.
    pub total_bytes: u64,
}

pub use mc_core::peers::DiscoveredPeer;
use mc_core::peers::{PeerSource, remembered, sort_peers};

/// Returns the shared peer cache path (`peers.json` in the per-user `mcl`
/// configuration directory).
#[must_use]
pub fn default_peer_cache_path() -> PathBuf {
    crate::config::Config::default_path()
        .parent()
        .map_or_else(|| PathBuf::from("peers.json"), |dir| dir.join("peers.json"))
}

/// Loads cached peers from `path`, returning an empty list if missing or invalid.
#[must_use]
pub fn load_cached_peers(path: &Path) -> Vec<DiscoveredPeer> {
    match try_load_cached_peers(path) {
        Ok(peers) => peers,
        Err(error) => {
            eprintln!("mc-daemon: ignored peer cache {}: {error}", path.display());
            Vec::new()
        }
    }
}

/// Loads cached peers and reports an unreadable or corrupt cache to the caller.
pub fn try_load_cached_peers(path: &Path) -> io::Result<Vec<DiscoveredPeer>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let peers = serde_json::from_slice::<Vec<DiscoveredPeer>>(&bytes).map_err(|error| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("invalid peer cache {}: {error}", path.display()),
        )
    })?;
    Ok(remembered(peers, Vec::new(), None))
}

/// Merges `fresh` peers ahead of any existing entries at `path` and atomically writes `peers.json`.
pub fn save_cached_peers(path: &Path, fresh: &[DiscoveredPeer]) -> io::Result<()> {
    let normalized = remembered(load_cached_peers(path), fresh.to_vec(), None);
    write_cached_peers(path, &normalized)
}

/// Normalizes `peers` and atomically replaces the cache at `path`.
pub fn write_cached_peers(path: &Path, peers: &[DiscoveredPeer]) -> io::Result<()> {
    let normalized = remembered(peers.to_vec(), Vec::new(), None);
    let payload = serde_json::to_vec_pretty(&normalized).map_err(io::Error::other)?;
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = tmp
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    tmp.write_all(&payload)?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

fn peer_endpoint(peer: &mc_discovery::peer::PeerRecord, local: DidShort) -> Option<SocketAddr> {
    if peer.did == local {
        return None;
    }
    let port = peer.link_port().filter(|port| *port != 0)?;
    Some(SocketAddr::from((peer.address()?, port)))
}

/// Discovers nearby Xiaomi / Lyra peers on `_lyra-mdns._udp`.
pub fn discover_peers(
    self_did: DidShort,
    local_uid_hash_hex: Option<&str>,
    timeout: Duration,
) -> Result<Vec<DiscoveredPeer>, Box<dyn std::error::Error>> {
    let mut browser = Browser::new()?.with_interval(Duration::from_secs(1));
    let mut query_succeeded = false;
    let mut last_query_err: Option<std::io::Error> = None;
    let deadline = Instant::now() + timeout;

    while Instant::now() < deadline {
        match browser.query_if_due() {
            Ok(true) => query_succeeded = true,
            Ok(false) => {}
            Err(error) => last_query_err = Some(error),
        }
        if let Err(error) = browser.poll() {
            last_query_err = Some(error);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    let mut peers = Vec::new();
    for peer in browser.peers().iter() {
        let Some(endpoint) = peer_endpoint(peer, self_did) else {
            continue;
        };
        let did = peer.did.to_text();
        let name = peer.model_name().unwrap_or(&did).to_owned();
        let uid_hash_hex = peer.advert().map_or_else(
            || "0000".to_owned(),
            |advert| {
                let hash = advert.account_hash();
                format!("{:02X}{:02X}", hash[0], hash[1])
            },
        );
        let device_type = peer
            .advert()
            .and_then(mc_proto::discovery::Advert::computer_device_type);
        let same_account = local_uid_hash_hex.is_some_and(|local| {
            !local.eq_ignore_ascii_case("0000") && uid_hash_hex.eq_ignore_ascii_case(local)
        });
        peers.push(DiscoveredPeer {
            did,
            name,
            ip: endpoint.ip().to_string(),
            port: endpoint.port(),
            uid_hash_hex,
            same_account,
            device_type,
            source: PeerSource::Discovery,
        });
    }
    for peer in browser.peers().iter().filter_map(|peer| {
        let error = peer.advert_error()?;
        Some((peer.did, error))
    }) {
        eprintln!(
            "mcl: warning: malformed mDNS AppData from {}: {}",
            peer.0, peer.1
        );
    }

    if peers.is_empty()
        && !query_succeeded
        && let Some(error) = last_query_err
    {
        return Err(error.into());
    }

    sort_peers(&mut peers);
    Ok(peers)
}

/// Discovers a nearby Xiaomi / Lyra peer on `_lyra-mdns._udp`.
///
/// If `filter` is provided, matches case-insensitively against the peer's short DID
/// or advertised device name. Otherwise returns the first discovered non-self peer
/// that advertises an IP address and UDP port.
pub fn discover_peer(
    self_did: DidShort,
    filter: Option<&str>,
    timeout: Duration,
) -> Result<(String, SocketAddr), Box<dyn std::error::Error>> {
    let mut browser = Browser::new()?.with_interval(Duration::from_secs(2));
    let _ = browser.query_if_due();
    let deadline = Instant::now() + timeout;
    let needle = filter.map(str::to_lowercase);

    while Instant::now() < deadline {
        let _ = browser.query_if_due();
        let _ = browser.poll()?;
        for peer in browser.peers().iter() {
            let Some(endpoint) = peer_endpoint(peer, self_did) else {
                continue;
            };
            let did = peer.did.to_text();
            let display = peer.model_name().unwrap_or(&did).to_owned();
            if let Some(needle) = &needle {
                let matches =
                    did.to_lowercase().contains(needle) || display.to_lowercase().contains(needle);
                if !matches {
                    continue;
                }
            }
            return Ok((format!("{display} ({did})"), endpoint));
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    Err(match filter {
        Some(target) => format!(
            "no Lyra peer matching {target:?} discovered within {}s",
            timeout.as_secs()
        )
        .into(),
        None => format!(
            "no Lyra peer discovered on _lyra-mdns._udp within {}s",
            timeout.as_secs()
        )
        .into(),
    })
}

/// Probes a known peer `SocketAddr` directly with a Lyra `Hello` handshake.
///
/// Useful when a peer has gone quiet on `_lyra-mdns._udp` (for example during
/// screen-off / idle power save) while its UDP/KCP port is still listening.
pub fn probe_peer_hello(
    self_did: DidShort,
    name: &str,
    peer: SocketAddr,
    local_uid_hash_hex: Option<&str>,
    timeout: Duration,
) -> Result<DiscoveredPeer, Box<dyn std::error::Error>> {
    let started = Instant::now();
    let deadline = started + timeout;
    let mut primary = PrimaryClient::open(peer, started)?;
    let account_hash = local_uid_hash_hex.unwrap_or("0000");
    let hello = HelloRole::Initiator.build(self_did, name, account_hash);
    primary.send(&hello.to_bytes())?;
    let peer_hello = primary
        .wait_until(deadline, |msg| {
            let h = Hello::parse(&msg.bytes).ok()?;
            (h.role == 2 && h.body_field == 4).then_some(h)
        })
        .map_err(|_| format!("timed out waiting for peer Hello from {peer}"))?;
    let did = peer_hello.device.device_id.clone();
    let device = &peer_hello.device;
    let peer_name = mc_core::peers::xiaomi_model(&device.hardware)
        .or_else(|| mc_core::peers::xiaomi_model(&device.name))
        .or_else(|| {
            [device.name.trim(), device.hardware.trim()]
                .into_iter()
                .find(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&did))
        })
        .unwrap_or(&did)
        .to_owned();
    let uid_hash_hex = if peer_hello.device.account_hash.is_empty() {
        "0000".to_owned()
    } else {
        peer_hello.device.account_hash
    };
    let same_account = local_uid_hash_hex.is_some_and(|local| {
        !local.eq_ignore_ascii_case("0000") && uid_hash_hex.eq_ignore_ascii_case(local)
    });
    let device_type = u8::try_from(peer_hello.device.device_type)
        .ok()
        .filter(|&value| value != 0);
    // A `Hello` reply proves this endpoint for this DID. Batch probes still
    // report ordinary discovery; a caller that probed a manually entered
    // address marks the peer with `PeerSource::mark_manual`.
    Ok(DiscoveredPeer {
        did,
        name: peer_name,
        ip: peer.ip().to_string(),
        port: peer.port(),
        uid_hash_hex,
        same_account,
        device_type,
        source: PeerSource::Discovery,
    })
}

/// Probes multiple candidate peer addresses (`"ip:port"`) concurrently using Lyra `Hello`.
///
/// Returns `(discovered_peers, failures)` in input order. Shared by the macOS FFI
/// host and the Windows GPUI shell so both platforms execute the same bounded probe plan.
#[must_use]
pub fn probe_peers_batch(
    self_did: DidShort,
    device_name: &str,
    targets: &[String],
    local_uid_hash_hex: Option<&str>,
    timeout: Duration,
) -> (Vec<DiscoveredPeer>, Vec<String>) {
    use std::sync::atomic::AtomicUsize;

    if targets.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let name = if device_name.trim().is_empty() {
        "MiConnectLite"
    } else {
        device_name.trim()
    };
    let next = AtomicUsize::new(0);
    let (sender, receiver) = std::sync::mpsc::channel();
    let worker_count = targets.len().min(8);
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let sender = sender.clone();
            let next = &next;
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(raw) = targets.get(index) else {
                        break;
                    };
                    let outcome = raw
                        .trim()
                        .parse::<SocketAddr>()
                        .map_err(|error| format!("invalid peer socket address {raw:?}: {error}"))
                        .and_then(|address| {
                            probe_peer_hello(self_did, name, address, local_uid_hash_hex, timeout)
                                .map_err(|error| format!("probe {raw}: {error}"))
                        });
                    if sender.send((index, outcome)).is_err() {
                        break;
                    }
                }
            });
        }
    });
    drop(sender);

    let mut outcomes: Vec<Option<Result<DiscoveredPeer, String>>> =
        (0..targets.len()).map(|_| None).collect();
    for (index, outcome) in receiver {
        if let Some(slot) = outcomes.get_mut(index) {
            *slot = Some(outcome);
        }
    }
    let mut peers = Vec::new();
    let mut failures = Vec::new();
    for (index, outcome) in outcomes.into_iter().enumerate() {
        match outcome {
            Some(Ok(peer)) => peers.push(peer),
            Some(Err(error)) => failures.push(error),
            None => failures.push(format!("probe {} did not report a result", targets[index])),
        }
    }
    (peers, failures)
}

/// Returns `true` for OS metadata / hidden junk files skipped during recursive folder expansion.
fn is_ignored_send_entry(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    name.is_empty()
        || name.starts_with('.')
        || name.eq_ignore_ascii_case("thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
}

/// Expands a list of local file and directory paths into regular files ready for sending.
///
/// Directories are walked recursively in deterministic sorted order; hidden dot-entries,
/// `.DS_Store`, `._*`, `Thumbs.db`, and `desktop.ini` are skipped. Symlinks are not
/// followed across directory cycles. Duplicate paths are removed while preserving order.
#[must_use]
pub fn expand_send_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    fn walk_dir(dir: &Path, out: &mut Vec<PathBuf>, seen: &mut std::collections::HashSet<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        children.sort();
        for child in children {
            if is_ignored_send_entry(&child) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&child) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                walk_dir(&child, out, seen);
            } else if meta.is_file() && seen.insert(child.clone()) {
                out.push(child);
            }
        }
    }

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for path in paths {
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        if meta.is_dir() {
            walk_dir(path, &mut out, &mut seen);
        } else if meta.is_file() && !is_ignored_send_entry(path) && seen.insert(path.clone()) {
            out.push(path.clone());
        }
    }
    out
}

/// Sends one or more files to a Lyra peer over the independent native stack.
pub fn send_files(options: &SendOptions) -> Result<SendReport, Box<dyn std::error::Error>> {
    send_files_with_progress(options, |_, _, _, _| {})
}

/// Sends one or more files while reporting `(filename, transferred_bytes, total_bytes, bytes_per_sec)`
/// periodically during streaming.
#[allow(clippy::too_many_lines)]
pub fn send_files_with_progress(
    options: &SendOptions,
    mut on_progress: impl FnMut(&str, u64, u64, u64),
) -> Result<SendReport, Box<dyn std::error::Error>> {
    if options.files.is_empty() {
        return Err("at least one file path is required".into());
    }
    let device_name = crate::platform::effective_device_name(&options.name);
    let mut file_specs = Vec::with_capacity(options.files.len());
    for (idx, path) in options.files.iter().enumerate() {
        let meta = std::fs::metadata(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a regular file", path.display()).into());
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("invalid UTF-8 filename: {}", path.display()))?
            .to_owned();
        let mime = guess_mime(path);
        file_specs.push((
            path.clone(),
            FileInfo {
                name,
                size: meta.len(),
                id: format!("file_id_{idx}"),
                hash: String::new(),
                mime_type: mime.to_owned(),
            },
        ));
    }

    let started = Instant::now();
    let deadline = started + options.timeout;

    // 1. Primary UDP/KCP link + Hello handshake
    let mut primary = PrimaryClient::open(options.peer, started)?;
    let account_hash = options
        .identity_bundle
        .as_ref()
        .map_or("0000", |b| b.uid_hash_hex.as_str());
    let hello = HelloRole::Initiator.build_for_bundle(
        options.identity,
        &device_name,
        account_hash,
        options.identity_bundle.as_ref(),
    );
    primary.send(&hello.to_bytes())?;
    println!(
        "-> hello to {} ({}, account {account_hash})",
        options.peer, device_name
    );

    let hello_deadline = started + Duration::from_secs(6).min(options.timeout);
    let peer_hello = primary
        .wait_until(hello_deadline, |msg| {
            let h = Hello::parse(&msg.bytes).ok()?;
            (h.role == 2 && h.body_field == 4).then_some(h)
        })
        .map_err(|_| format!("timed out waiting for peer Hello from {}", options.peer))?;
    println!(
        "<- peer hello from {:?} (id {}, account {})",
        peer_hello.device.name, peer_hello.device.device_id, peer_hello.device.account_hash
    );

    // 2. Service offer -> offer ack
    let target_service = if peer_hello.device.device_type == u64::from(TYPE_COMPUTER) {
        SERVICE_FILE_TRANSFER_MAC
    } else {
        SERVICE_FILE_TRANSFER_PHONE
    };
    let uid_feature = options
        .identity_bundle
        .as_ref()
        .filter(|b| {
            peer_hello
                .device
                .account_hash
                .eq_ignore_ascii_case(&b.uid_hash_hex)
        })
        .map(|b| mc_identity::account_pair::build_uid_feature(&b.user_id));
    let is_pc_identity = options.identity_bundle.as_ref().is_some_and(|b| {
        matches!(
            b.device_type,
            4 | 21 // TYPE_PC / TYPE_OTHER_PC use TRUST_MISHARE (48) on HyperOS
        )
    });
    let trust_level = if uid_feature.is_some() && !is_pc_identity {
        announce::TRUST_LEVEL_SAME_ACCOUNT
    } else {
        announce::TRUST_LEVEL_EVERY_ONE
    };
    let tx = random_tx_id()?;
    primary.send(&announce::build_service_offer_with_trust(
        target_service,
        trust_level,
        uid_feature.as_deref(),
        tx,
    ))?;
    primary.wait_until(deadline, |msg| {
        if msg.kind != Some(announce::KIND) {
            return None;
        }
        let ann = Announcement::parse(&msg.bytes).ok()?;
        (ann.sent_at == tx && ann.category == 5).then_some(())
    })?;
    println!("<- service offer acknowledged (trust_level {trust_level})");

    // 3 & 4. Authenticate link (same-account AccountPairHandshake when enrolled & matching,
    //        otherwise KeyAgree fallback).
    let record_key = authenticate_primary_link(
        &mut primary,
        &peer_hello,
        tx,
        (1, 0),
        options.identity_bundle.as_ref(),
        deadline,
        None,
    )?;

    // 5. Protected logical connection request embedding PortRequest
    let mut transport_key_bytes = [0_u8; 32];
    let mut channel_random = [0_u8; 32];
    fill_random(&mut transport_key_bytes)?;
    fill_random(&mut channel_random)?;
    let port_request = PortRequest {
        peer_channel: LOCAL_CHANNEL_ID,
        transport_key: transport_key_bytes,
        initiator_random: channel_random.to_vec(),
    };
    let logi_req = ConnectionRequest {
        service: target_service.to_owned(),
        private_data: port_request.to_user_info_with_app(
            0,
            USER_INFO_PLATFORM_DESKTOP,
            USER_INFO_APP_ID,
        ),
    }
    .encode();
    primary.send(&announce::wrap_protected_initiator(
        tx,
        &record_key.seal(&logi_req)?,
    ))?;

    let logi_status = primary.wait_until(deadline, |msg| {
        if msg.kind != Some(announce::KIND) {
            return None;
        }
        let ann = Announcement::parse(&msg.bytes).ok()?;
        if ann.sent_at != tx {
            return None;
        }
        let body = ann.protected_body.as_deref()?;
        let plain = record_key.open(body).ok()?;
        let (status, _) = logical::connection_response_status(&plain).ok()?;
        Some(status)
    })?;
    if logi_status != 0 {
        return Err(format!("peer rejected logical connection with status {logi_status}").into());
    }

    // 6. Send logical ACK and await kind-41 PortResponse
    primary.send(&announce::wrap_protected_initiator(
        tx,
        &record_key.seal(&logical::response_ack(0))?,
    ))?;
    let port_response = primary.wait_until(deadline, |msg| {
        if msg.kind != Some(KIND_ENCRYPTED) {
            return None;
        }
        let (env, _) = Envelope::parse(&msg.bytes).ok()?;
        let payload = decode_kind41_payload(&record_key, &env.body).ok()?;
        PortResponse::decode(&payload).ok()
    })?;
    println!(
        "<- negotiated secondary channel {} on UDP {}",
        port_response.local_channel, port_response.local_port
    );

    // 7. Secondary UDP/KCP channel: SocketNegotiation -> selector 4 + TlvHandshake
    let channel_addr = SocketAddr::new(options.peer.ip(), port_response.local_port);
    let transport_key = RecordKey::new(&transport_key_bytes);
    let mut channel = ChannelClient::open(channel_addr, transport_key, started)?;

    let negotiation = SocketNegotiation {
        target_channel: port_response.local_channel,
        sync_send: true,
        mtu: DEFAULT_CHANNEL_MTU,
    }
    .encode();
    channel.send_plain(&negotiation)?;

    let mut neg_acked = false;
    let mut handshake: Option<ExpressHandshake> = None;
    while !neg_acked || handshake.is_none() {
        if Instant::now() >= deadline {
            return Err("timed out waiting for Express handshake on secondary channel".into());
        }
        primary.tick()?;
        for raw in channel.poll_raw()? {
            if !neg_acked && let Some(mtu) = decode_negotiation_mtu(&raw) {
                channel.set_mtu(mtu);
                neg_acked = true;
                continue;
            }
            if let Some(express_bytes) = channel.decode_express_bytes(&raw)? {
                let frame = ExpressFrame::decode(&express_bytes)?;
                if frame.selector == SELECTOR_HANDSHAKE {
                    handshake = Some(ExpressHandshake::decode(frame)?);
                    // Some HyperOS builds proceed straight to encrypted Express frames.
                    neg_acked = true;
                }
            }
        }
    }
    let handshake = handshake.expect("checked above");
    println!(
        "<- express handshake (peer TCP port {}, {} connections)",
        handshake.data_port, handshake.data_conns
    );

    // 8. Connect TCP data sockets
    let data_addr = SocketAddr::new(options.peer.ip(), handshake.data_port);
    let conn_count = usize::try_from(handshake.data_conns)
        .unwrap_or(4)
        .clamp(1, 8);
    let mut data_client = ExpressDataClient::connect(data_addr, &handshake.trans_key, conn_count)?;

    // 9. Send FileSendRequest and wait for peer acceptance
    let task_id = random_uuid()?;
    let request = FileSendRequest {
        version: 1,
        device_name: device_name.clone(),
        task_id: task_id.clone(),
        thumbnail: Vec::new(),
        files: file_specs.iter().map(|(_, info)| info.clone()).collect(),
    };
    let mut next_sn = 0_i32;
    channel.send_byte_stream(next_sn, &request.encode_envelope())?;
    next_sn += 1;
    println!(
        "-> sent file offer ({} file(s), task {task_id}); waiting for acceptance",
        file_specs.len()
    );

    let response = channel.wait_file_protocol(&mut primary, deadline, |proto| {
        if proto.msg_type == TYPE_SEND_REQUEST_RESPONSE {
            FileSendRequestResponse::decode(&proto.data).ok()
        } else {
            None
        }
    })?;
    if response.reject_reason != 0 {
        data_client.close();
        return Err(format!(
            "peer rejected file offer (reason {})",
            response.reject_reason
        )
        .into());
    }
    println!(
        "<- peer accepted file offer (version {}, task {:?})",
        response.version, response.task_id
    );

    // 10. Stream each file: StreamSend -> StreamRcvBegin -> TCP streamlets -> StreamRcvEnd
    let control_timeout = options.timeout.max(Duration::from_secs(60));
    let mut total_bytes = 0_u64;
    for (index, (path, info)) in file_specs.iter().enumerate() {
        let stream_id = i32::try_from(index + 1)?;
        let stream_send = file_stream_send(stream_id, info);
        channel.send_express(&stream_send.encode())?;
        println!(
            "-> sent stream offer {:?} ({} bytes, stream {stream_id})",
            info.name, info.size
        );

        let begin_deadline = Instant::now() + control_timeout;
        let begin = channel.wait_express(&mut primary, begin_deadline, |frame| {
            if frame.selector == SELECTOR_STREAM_RCV_BEGIN {
                let b = StreamRcvBegin::decode(frame).ok()?;
                (b.stream_id == stream_id).then_some(b)
            } else {
                None
            }
        })?;
        println!(
            "-> streaming {:?} ({} bytes, stream {}, mode {})",
            info.name, info.size, begin.stream_id, begin.mode
        );

        let mut file = File::open(path)?;
        let expected_size = info.size;
        let file_label = info.name.as_str();
        // Keep primary KCP keepalive ACKs/Pongs flowing while streaming large
        // files over TCP: both HyperOS and `receive_probe` send periodic KCP
        // keepalive pings on the primary UDP link and reset the Express TCP
        // sockets if pings go unacknowledged for ~25-30 s.
        let _ = primary.socket.set_nonblocking(true);
        let send_result = data_client.send_stream_with_progress(
            stream_id,
            &mut file,
            DEFAULT_CHUNK_SIZE,
            |transferred, rate| {
                let _ = primary.pump_keepalive_nonblocking();
                let _ = channel.flush_kcp();
                on_progress(file_label, transferred, expected_size, rate);
            },
        );
        let _ = primary.pump_keepalive_nonblocking();
        let _ = primary.socket.set_nonblocking(false);
        let _ = primary.socket.set_read_timeout(Some(POLL_INTERVAL));
        let sent = send_result?;
        on_progress(file_label, sent, expected_size.max(sent), 0);
        total_bytes += sent;

        let end_deadline = Instant::now() + control_timeout;
        let end = channel.wait_express(&mut primary, end_deadline, |frame| {
            if frame.selector == SELECTOR_STREAM_RCV_END {
                let e = StreamRcvEnd::decode(frame).ok()?;
                (e.stream_id == stream_id).then_some(e)
            } else {
                None
            }
        })?;
        if end.result != 1 {
            data_client.close();
            return Err(format!(
                "peer reported failure for stream {} (result {})",
                end.stream_id, end.result
            )
            .into());
        }
        println!("<- peer confirmed {:?} ({sent} bytes)", info.name);
    }

    // 11. FileSendComplete -> FileSendCompleteResponse
    let complete = FileSendComplete {
        version: 1,
        task_id: task_id.clone(),
    };
    channel.send_byte_stream(next_sn, &complete.encode_complete())?;
    let complete_deadline = Instant::now() + control_timeout;
    let _ack = channel.wait_file_protocol(&mut primary, complete_deadline, |proto| {
        if proto.msg_type == TYPE_SEND_COMPLETE_RESPONSE {
            FileSendComplete::decode(&proto.data).ok()
        } else {
            None
        }
    })?;
    data_client.close();
    println!(
        "=> transfer complete (task {task_id}, {} file(s), {total_bytes} bytes)",
        file_specs.len()
    );

    Ok(SendReport {
        task_id,
        files_sent: file_specs.len(),
        total_bytes,
    })
}

fn file_stream_send(stream_id: i32, info: &FileInfo) -> StreamSend {
    StreamSend {
        reserved: 0,
        stream_id,
        content_length: i64::try_from(info.size).unwrap_or(-1),
        filename: info.name.clone(),
        // Keep stream metadata consistent with FileSendRequest. Leaving this
        // empty forced receivers to infer document routing from the extension.
        mime_type: info.mime_type.clone(),
        extra: info.id.clone(),
    }
}

/// Configuration for a native bidirectional clipboard sync session.
pub struct ClipboardSyncOptions {
    /// Local short device ID.
    pub identity: DidShort,
    /// Display name sent in the Lyra Hello greeting.
    pub name: String,
    /// Target peer UDP address (`ip:port`).
    pub peer: SocketAddr,
    /// Optional duration limit (`None` runs until `stop` is signaled).
    pub duration: Option<Duration>,
    /// Handshake timeout.
    pub timeout: Duration,
    /// Optional Xiaomi-signed certificate bundle for same-account `AccountPairHandshake`.
    pub identity_bundle: Option<IdentityCertBundle>,
}

/// Runs bidirectional clipboard sync with a peer over `com.milink.service:universalClipboard`
/// using the macOS general pasteboard.
pub fn sync_clipboard(
    options: &ClipboardSyncOptions,
    stop: &AtomicBool,
) -> Result<(), Box<dyn std::error::Error>> {
    sync_clipboard_with_events(options, stop, None)
}

/// Runs bidirectional clipboard sync with structured [`crate::NativeEvent`] callbacks.
pub fn sync_clipboard_with_events(
    options: &ClipboardSyncOptions,
    stop: &AtomicBool,
    on_event: Option<&dyn Fn(crate::NativeEvent)>,
) -> Result<(), Box<dyn std::error::Error>> {
    let bridge = ClipboardBridge::new(options.identity.to_text(), SystemPasteboard::new())?;
    sync_clipboard_with_bridge_and_events(options, bridge, stop, on_event)
}

/// Runs bidirectional clipboard sync over an authenticated Lyra service channel.
#[cfg(test)]
pub(crate) fn sync_clipboard_with_bridge<P: Pasteboard>(
    options: &ClipboardSyncOptions,
    bridge: ClipboardBridge<P>,
    stop: &AtomicBool,
) -> Result<(), Box<dyn std::error::Error>> {
    sync_clipboard_with_bridge_and_events(options, bridge, stop, None)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn sync_clipboard_with_bridge_and_events<P: Pasteboard>(
    options: &ClipboardSyncOptions,
    mut bridge: ClipboardBridge<P>,
    stop: &AtomicBool,
    on_event: Option<&dyn Fn(crate::NativeEvent)>,
) -> Result<(), Box<dyn std::error::Error>> {
    let started = Instant::now();
    let handshake_deadline = started + options.timeout;
    let device_name = crate::platform::effective_device_name(&options.name);

    // When enrolled for same-account trust, try opening the native 00150323 MessageCenter
    // mesh link directly (used by HyperOS phones for topic.name:universalClipboard).
    // Fall back to the com.milink.service:universalClipboard secondary channel for
    // mcl-to-mcl peers or non-same-account sessions.
    if let Some(bundle) = &options.identity_bundle {
        match open_mesh_initiator(
            options.identity,
            &device_name,
            options.peer,
            bundle,
            handshake_deadline,
            true,
            Some(stop),
        ) {
            Ok((mut primary, mut mesh)) => {
                println!(
                    "Connected native same-account clipboard mesh (00150323) to {} (Ctrl-C to stop)",
                    options.peer
                );
                if let Some(cb) = on_event {
                    cb(crate::NativeEvent::MeshSynced {
                        peer_did: mesh.peer_did.clone(),
                    });
                }
                let mut last_poll = Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or_else(Instant::now);
                while options
                    .duration
                    .is_none_or(|limit| started.elapsed() < limit)
                    && !stop.load(Ordering::Relaxed)
                {
                    for msg in primary.tick()? {
                        if let Err(error) = mesh.handle_message(
                            &mut primary,
                            &msg,
                            &device_name,
                            Some(bundle),
                            &mut bridge,
                            on_event,
                        ) {
                            eprintln!("<- mesh 00150323 error: {error}");
                        }
                    }
                    if primary.last_ping.elapsed() >= Duration::from_secs(15) {
                        primary.send_keepalive_ping()?;
                    }
                    if primary.last_rx.elapsed() >= Duration::from_secs(45) {
                        return Err("clipboard mesh peer keepalive timed out".into());
                    }
                    if last_poll.elapsed() >= Duration::from_millis(200) {
                        last_poll = Instant::now();
                        if let Ok(Some(pkt)) = bridge.poll_local()
                            && let Ok(msg) = BroadcastMessage::decode(&pkt.base, &pkt.extend)
                        {
                            mesh.send_clipboard_broadcast(&mut primary, &msg)?;
                            if let Some(cb) = on_event {
                                cb(crate::NativeEvent::ClipboardSent {
                                    sequence: pkt.sequence,
                                    channel: "mesh".to_owned(),
                                    preview: crate::receive_probe::clipboard_packet_preview(&pkt),
                                });
                            }
                            println!(
                                "-> pushed local clipboard via 00150323 MessageCenter (seq {})",
                                pkt.sequence
                            );
                        }
                    }
                }
                return Ok(());
            }
            Err(error) => {
                eprintln!(
                    "<- mesh 00150323 open failed ({error}); falling back to service channel"
                );
            }
        }
    }

    let (mut primary, mut channel, _peer_hello, _tx, _shared_mesh) = negotiate_service_channel(
        options.identity,
        &device_name,
        options.peer,
        SERVICE_CLIPBOARD,
        options.identity_bundle.as_ref(),
        handshake_deadline,
        Some(stop),
        false,
    )?;
    println!(
        "Connected native clipboard channel to {} (Ctrl-C to stop)",
        options.peer
    );

    let mut mesh = MeshSession::new();
    for msg in primary.take_queued() {
        let _ = mesh.handle_message(
            &mut primary,
            &msg,
            &device_name,
            options.identity_bundle.as_ref(),
            &mut bridge,
            on_event,
        );
    }

    let mut last_poll = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    while options
        .duration
        .is_none_or(|limit| started.elapsed() < limit)
        && !stop.load(Ordering::Relaxed)
    {
        for msg in primary.tick()? {
            if let Err(error) = mesh.handle_message(
                &mut primary,
                &msg,
                &device_name,
                options.identity_bundle.as_ref(),
                &mut bridge,
                on_event,
            ) {
                eprintln!("<- mesh 00150323 error: {error}");
            }
        }
        if primary.last_ping.elapsed() >= Duration::from_secs(15) {
            primary.send_keepalive_ping()?;
        }
        if primary.last_rx.elapsed() >= Duration::from_secs(45) {
            return Err("clipboard channel peer keepalive timed out".into());
        }
        for raw in channel.poll_raw()? {
            if let Some(ChannelPayload::Message {
                payload,
                message_type,
            }) = channel.decode_channel_payload(&raw)?
                && message_type == super::receive_probe::CLIP_MESSAGE_TYPE
                && let Ok(packet) = ClipPacket::decode(&payload)
            {
                crate::receive_probe::apply_incoming_clipboard(&mut bridge, &packet, on_event);
            }
        }
        if last_poll.elapsed() >= Duration::from_millis(200) {
            last_poll = Instant::now();
            if let Ok(Some(pkt)) = bridge.poll_local() {
                if mesh.is_ready()
                    && let Ok(msg) = BroadcastMessage::decode(&pkt.base, &pkt.extend)
                {
                    mesh.send_clipboard_broadcast(&mut primary, &msg)?;
                    if let Some(cb) = on_event {
                        cb(crate::NativeEvent::ClipboardSent {
                            sequence: pkt.sequence,
                            channel: "mesh".to_owned(),
                            preview: crate::receive_probe::clipboard_packet_preview(&pkt),
                        });
                    }
                    println!(
                        "-> pushed local clipboard via 00150323 MessageCenter (seq {})",
                        pkt.sequence
                    );
                }
                channel.send_message(super::receive_probe::CLIP_MESSAGE_TYPE, &pkt.encode())?;
                if let Some(cb) = on_event {
                    cb(crate::NativeEvent::ClipboardSent {
                        sequence: pkt.sequence,
                        channel: "channel".to_owned(),
                        preview: crate::receive_probe::clipboard_packet_preview(&pkt),
                    });
                }
                println!("-> pushed local clipboard update (seq {})", pkt.sequence);
            }
        }
    }
    Ok(())
}

/// Proactively opens a same-account `00150323` logical connection to a peer and sends our
/// initial `SyncFrame` so `MessageCenter` clipboard topics can flow immediately in both directions.
fn open_mesh_initiator(
    identity: DidShort,
    name: &str,
    peer: SocketAddr,
    bundle: &IdentityCertBundle,
    deadline: Instant,
    reset_device_type: bool,
    stop: Option<&AtomicBool>,
) -> Result<(PrimaryClient, MeshSession), Box<dyn std::error::Error>> {
    ensure_not_cancelled(stop)?;
    let started = Instant::now();
    let mut primary = PrimaryClient::open(peer, started)?;
    let hello =
        HelloRole::Initiator.build_for_bundle(identity, name, &bundle.uid_hash_hex, Some(bundle));
    primary.send(&hello.to_bytes())?;

    let peer_hello = primary.wait_until_with_stop(deadline, stop, |msg| {
        let h = Hello::parse(&msg.bytes).ok()?;
        (h.role == 2 && h.body_field == 4).then_some(h)
    })?;
    if !peer_hello
        .device
        .account_hash
        .eq_ignore_ascii_case(&bundle.uid_hash_hex)
    {
        return Err("peer account hash does not match local enrolled bundle".into());
    }

    let tx = random_tx_id()?;
    let (mut handshake, offer) = MeshInitiator::start(bundle, tx, 1);
    primary.send(&offer)?;

    let (key, peer_seq) = loop {
        ensure_not_cancelled(stop)?;
        let frame = primary.wait_until_with_stop(deadline, stop, |msg| {
            if msg.kind != Some(announce::KIND) {
                return None;
            }
            let ann = Announcement::parse(&msg.bytes).ok()?;
            handshake.accepts(&ann).then_some(ann)
        })?;
        match handshake.advance(&frame, Some(bundle))? {
            MeshInitiatorStep::Pending => {}
            MeshInitiatorStep::Reply(bytes) => primary.send(&bytes)?,
            MeshInitiatorStep::Rejected { code, .. } => {
                return Err(format!("peer rejected 00150323 account pair status {code}").into());
            }
            MeshInitiatorStep::Connected {
                key,
                peer_seq,
                tx,
                local_seq,
            } => {
                let ack = crate::mesh_initiator::connection_ack(tx, local_seq, peer_seq, &key)?;
                primary.send(&ack)?;
                if reset_device_type && device_type_reset_needed() {
                    // The phone keeps `device_type` immutable while this did is online
                    // in `lyra-net-repo`; drop any cached entry (for example TYPE_PAD
                    // from notification sync, or the older OtherPc experiment) before
                    // re-registering as the computer identity.
                    let offline = build_mesh_offline_notify_frame(name, bundle);
                    let packet =
                        crate::mesh_initiator::sync_frame_packet(peer_seq, &key, &offline)?;
                    primary.send(&packet)?;
                    // Give the phone's DevRepo a beat to process the offline
                    // change before the type-14 SyncFrame arrives; a back-to-back
                    // pair is ignored in the same way the mirror pre-cast was.
                    let wait_until = Instant::now() + Duration::from_millis(80);
                    while Instant::now() < wait_until {
                        ensure_not_cancelled(stop)?;
                        let _ = primary.tick_and_queue();
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                let sync = build_mesh_sync_frame_with_options(name, bundle, false);
                let packet = crate::mesh_initiator::sync_frame_packet(peer_seq, &key, &sync)?;
                primary.send(&packet)?;
                println!(
                    "-> mesh 00150323 sent SyncFrame to peer_seq={peer_seq} ({} bytes plaintext)",
                    sync.len()
                );
                break (key, peer_seq);
            }
        }
    };

    let mesh = MeshSession {
        stage: MeshStage::Protected {
            tx,
            peer_seq,
            key,
            response_sent: true,
            synced: true,
        },
        peer_did: peer_hello.device.device_id,
    };
    Ok((primary, mesh))
}

enum MeshStage {
    Idle,
    WaitingNotify {
        tx: u64,
        peer_seq: u8,
    },
    WaitingFinished {
        tx: u64,
        peer_seq: u8,
        responder: Box<AccountPairResponder>,
    },
    Protected {
        tx: u64,
        peer_seq: u8,
        key: Box<RecordKey>,
        response_sent: bool,
        synced: bool,
    },
}

pub(crate) struct MeshSession {
    stage: MeshStage,
    peer_did: String,
}

impl MeshSession {
    fn new() -> Self {
        Self {
            stage: MeshStage::Idle,
            peer_did: String::new(),
        }
    }

    fn is_ready(&self) -> bool {
        matches!(self.stage, MeshStage::Protected { synced: true, .. })
    }

    /// Hands the authenticated Mesh key to a `MirrorPrimaryBridge` so mirror
    /// and camera setup can keep using this already-open `00150323` link
    /// instead of dropping it as an opaque primary.
    pub(crate) fn into_shared_mesh(self) -> Option<(u64, u8, Box<RecordKey>)> {
        match self.stage {
            MeshStage::Protected {
                tx,
                peer_seq,
                key,
                synced: true,
                ..
            } => Some((tx, peer_seq, key)),
            _ => None,
        }
    }

    fn send_clipboard_broadcast(
        &mut self,
        primary: &mut PrimaryClient,
        msg: &BroadcastMessage,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let MeshStage::Protected { peer_seq, key, .. } = &self.stage else {
            return Ok(());
        };
        // The phone's own UniClip traffic uses the same sequence id for the
        // broadcast version (`base[0] >> 1`) and for the MessageCenter topic
        // item's low nibble. Keep both in sync instead of advancing a
        // separate mesh counter.
        let payload = encode_message_center_clipboard(msg.version & 0x0f, msg);
        let mut body = vec![*peer_seq, 1];
        body.extend_from_slice(&key.seal(&payload)?);
        let packet = Envelope::new(KIND_ENCRYPTED, body).to_vec();
        primary.send(&packet)?;
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn handle_message<P: Pasteboard>(
        &mut self,
        primary: &mut PrimaryClient,
        msg: &Message,
        local_name: &str,
        identity_bundle: Option<&IdentityCertBundle>,
        bridge: &mut ClipboardBridge<P>,
        on_event: Option<&dyn Fn(crate::NativeEvent)>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if msg.kind == Some(KIND_ENCRYPTED) {
            if let MeshStage::Protected {
                peer_seq,
                key,
                synced,
                ..
            } = &mut self.stage
            {
                let (env, _) = Envelope::parse(&msg.bytes)?;
                let plain = decode_kind41_payload(key, &env.body)?;
                let module_id = plain.first().copied().unwrap_or(0xff);
                if module_id == MODULE_ID_MESSAGE_CENTER {
                    match decode_message_center_clipboard(&plain) {
                        Ok(Some((seq, clip))) => {
                            let (base, extend) = clip.encode();
                            let pkt = ClipPacket {
                                sequence: u64::from(seq),
                                source_did: self.peer_did.clone(),
                                base,
                                extend,
                                full_text: None,
                            };
                            crate::receive_probe::apply_incoming_clipboard(bridge, &pkt, on_event);
                        }
                        Ok(None) => {
                            println!(
                                "<- mesh kind-41 module=1 non-clipboard ({} bytes)",
                                plain.len()
                            );
                        }
                        Err(error) => {
                            eprintln!("<- mesh MessageCenter decode error: {error}");
                        }
                    }
                } else if module_id == 0
                    && let Ok(outer) = mc_proto::pb::decode(&plain[1..])
                {
                    let sync_type = mc_proto::pb::varint(&outer, 1);
                    if sync_type == Some(1)
                        && let Some(bundle) = identity_bundle
                    {
                        let reply = build_mesh_reply_sync_frame(local_name, bundle);
                        let mut body = vec![*peer_seq, 1];
                        body.extend_from_slice(&key.seal(&reply)?);
                        let packet = Envelope::new(KIND_ENCRYPTED, body).to_vec();
                        primary.send(&packet)?;
                        *synced = true;
                        if let Some(cb) = on_event {
                            cb(crate::NativeEvent::MeshSynced {
                                peer_did: self.peer_did.clone(),
                            });
                        }
                        println!(
                            "-> mesh 00150323 sent ReplySyncFrame to peer_seq={peer_seq} ({} bytes plaintext)",
                            reply.len()
                        );
                    } else if sync_type == Some(2) {
                        println!(
                            "<- mesh 00150323 received ReplySyncFrame ({} bytes plaintext)",
                            plain.len()
                        );
                    } else {
                        println!(
                            "<- mesh kind-41 module=0 sync_type={sync_type:?} ({} bytes)",
                            plain.len()
                        );
                    }
                } else {
                    println!("<- mesh kind-41 module={module_id} ({} bytes)", plain.len());
                }
            }
            return Ok(());
        }
        if msg.kind != Some(announce::KIND) {
            return Ok(());
        }
        let Ok(frame) = Announcement::parse(&msg.bytes) else {
            return Ok(());
        };
        let tx = frame.sent_at;
        let current = std::mem::replace(&mut self.stage, MeshStage::Idle);
        match (current, &frame.account_pair) {
            (MeshStage::Idle, _)
                if frame.category == 5
                    && frame.services.iter().any(|s| s.name == SERVICE_LYRA_MESH)
                    && let Some(bundle) = identity_bundle =>
            {
                let peer_seq = u8::try_from(frame.sequence).unwrap_or(1);
                let uid_feature = mc_identity::account_pair::build_uid_feature(&bundle.user_id);
                primary.send(&announce::build_offer_ack_with_trust(
                    tx,
                    announce::TRUST_LEVEL_SAME_ACCOUNT,
                    Some(&uid_feature),
                ))?;
                println!(
                    "<- mesh 00150323 offer (tx {tx}, peer_seq {peer_seq}); sent same-account ack"
                );
                self.stage = MeshStage::WaitingNotify { tx, peer_seq };
            }
            (
                MeshStage::WaitingNotify {
                    tx: expected,
                    peer_seq,
                },
                Some(AccountPairMessage::ClientNotify(km)),
            ) if expected == tx
                && frame.category == 6
                && let Some(bundle) = identity_bundle =>
            {
                let (responder, server_km, enc_cred) =
                    AccountPairResponder::respond_client_notify(bundle, km)?;
                primary.send(&announce::build_account_server_notify(
                    &server_km.random,
                    &server_km.point,
                    &enc_cred,
                    tx,
                ))?;
                println!("-> mesh 00150323 account pair server notify");
                self.stage = MeshStage::WaitingFinished {
                    tx,
                    peer_seq,
                    responder: Box::new(responder),
                };
            }
            (
                MeshStage::WaitingNotify {
                    tx: expected,
                    peer_seq,
                },
                None,
            ) if expected == tx && frame.category == 6 => {
                // Tell peer we do not have a cached session credential so it falls back
                // to the second queued handshake (AccountPairHandshake).
                primary.send(&announce::build_file_signed_out_response(tx))?;
                println!("-> mesh 00150323 requested fallback to AccountPairHandshake");
                self.stage = MeshStage::WaitingNotify {
                    tx: expected,
                    peer_seq,
                };
            }
            (
                MeshStage::WaitingFinished {
                    tx: expected,
                    peer_seq,
                    responder,
                },
                Some(AccountPairMessage::ClientFinished { encrypted_cred, .. }),
            ) if expected == tx && frame.category == 6 => {
                let (proof, key, peer_did) = responder.finish_client_finished(encrypted_cred)?;
                primary.send(&announce::build_account_server_finished(&proof, tx))?;
                println!("<- mesh 00150323 mutual auth succeeded (peer did {peer_did})");
                self.peer_did = peer_did;
                self.stage = MeshStage::Protected {
                    tx,
                    peer_seq,
                    key: Box::new(key),
                    response_sent: false,
                    synced: false,
                };
            }
            (
                MeshStage::Protected {
                    tx: expected,
                    peer_seq,
                    key,
                    mut response_sent,
                    synced,
                },
                _,
            ) if expected == tx => {
                if let Some(body) = frame.protected_body.as_deref()
                    && let Ok(plain) = key.open(body)
                {
                    if !response_sent && let Ok(req) = ConnectionRequest::decode(&plain) {
                        println!(
                            "<- mesh 00150323 logical request {:?} (private_data {} bytes)",
                            req.service,
                            req.private_data.len()
                        );
                        let resp = key.seal(&logical::connection_response(0, &[]))?;
                        primary.send(&announce::wrap_protected(tx, &resp))?;
                        response_sent = true;
                    } else if let Ok(status) = logical::response_ack_status(&plain) {
                        println!("<- mesh 00150323 logical ack (status {status})");
                    }
                }
                self.stage = MeshStage::Protected {
                    tx: expected,
                    peer_seq,
                    key,
                    response_sent,
                    synced,
                };
            }
            (other, _) => {
                self.stage = other;
            }
        }
        Ok(())
    }
}

/// Builds a `00150323` `module_id = 0` `SyncFrame` with optional `NotificationTrans`
/// support. When `notification_sync` is `true`, advertises `TYPE_PAD` (`2`) and
/// `com.milink.service:NotificationTrans` so `HyperOS` routes lock-screen
/// notifications over local LAN `00150323` `notifi_trans` instead of cloud push.
pub(crate) fn build_mesh_sync_frame_with_options(
    local_name: &str,
    bundle: &IdentityCertBundle,
    notification_sync: bool,
) -> Vec<u8> {
    let dev = encode_trusted_device_info(local_name, bundle, notification_sync);
    let mut sync = mc_proto::pb::Encoder::new();
    sync.varint(1, 1).bytes(2, &dev);

    let mut outer = mc_proto::pb::Encoder::new();
    outer.varint(1, 1).bytes(5, sync.as_slice());

    let mut payload = Vec::with_capacity(1 + outer.as_slice().len());
    payload.push(0x00); // module_id = 0 (lyra-net-sync)
    payload.extend_from_slice(outer.as_slice());
    payload
}

/// Builds a `00150323` `module_id = 0` `ChangeNotifyFrame` (`cmd = 3`, `field 7`)
/// with `change_type = 7` (`DEVICE_OFFLINE`) so the peer's `lyra-net-repo` removes
/// any cached `TrustedDeviceInfoInner` (whose `device_type` is immutable while online)
/// before a subsequent `SyncFrame` re-registers the device with an updated `device_type`.
pub(crate) fn build_mesh_offline_notify_frame(
    local_name: &str,
    bundle: &IdentityCertBundle,
) -> Vec<u8> {
    let dev = encode_trusted_device_info(local_name, bundle, false);
    let mut notify = mc_proto::pb::Encoder::new();
    notify
        .varint(1, 7) // change_type = DEVICE_OFFLINE
        .text(3, &bundle.did_short)
        .bytes(4, &dev);

    let mut frame = mc_proto::pb::Encoder::new();
    frame.varint(1, 3).bytes(7, notify.as_slice());
    let mut out = Vec::with_capacity(1 + frame.as_slice().len());
    out.push(0); // module_id = 0 (lyra networking sync)
    out.extend_from_slice(frame.as_slice());
    out
}

/// Whether this build must take the peer's cached device entry offline before
/// re-registering it with the platform's `device_type`.
///
/// A phone can keep a stale type cached for this DID: `TYPE_PAD` (`2`) from
/// the receiver's notification Mesh, or `OtherPc` (`21`) from older Windows
/// builds. Any type-14 registration is ignored until that entry is taken
/// offline. Camera sync and the mirror pre-cast clear it before advertising
/// the unified `TYPE_COMPUTER` (`14`). `HyperOS` caches the type the same way on
/// macOS, so this must not be gated to Windows. Live replies never send this
/// frame again.
#[must_use]
pub(crate) const fn device_type_reset_needed() -> bool {
    true
}

/// Builds a `00150323` `module_id = 0` `ReplySyncFrame` (`type = 2`, `field 6 = ReplySyncFrame`)
/// advertising this computer as an online same-account device in the peer's `lyra-net-sync` `DevRepo`.
pub(crate) fn build_mesh_reply_sync_frame(
    local_name: &str,
    bundle: &IdentityCertBundle,
) -> Vec<u8> {
    build_mesh_reply_sync_frame_with_options(local_name, bundle, false)
}

/// Builds a `00150323` `module_id = 0` `ReplySyncFrame` with optional `NotificationTrans`
/// support.
pub(crate) fn build_mesh_reply_sync_frame_with_options(
    local_name: &str,
    bundle: &IdentityCertBundle,
    notification_sync: bool,
) -> Vec<u8> {
    let dev = encode_trusted_device_info(local_name, bundle, notification_sync);
    let mut reply_sync = mc_proto::pb::Encoder::new();
    reply_sync.varint(1, 1).varint(2, 1).bytes(3, &dev);

    let mut outer = mc_proto::pb::Encoder::new();
    outer.varint(1, 2).bytes(6, reply_sync.as_slice());

    let mut payload = Vec::with_capacity(1 + outer.as_slice().len());
    payload.push(0x00); // module_id = 0 (lyra-net-sync)
    payload.extend_from_slice(outer.as_slice());
    payload
}

fn encode_service_info(app_name: &str, service_name: &str) -> Vec<u8> {
    encode_service_info_with_data(app_name, service_name, None)
}

fn encode_service_info_with_data(
    app_name: &str,
    service_name: &str,
    service_data: Option<&[u8]>,
) -> Vec<u8> {
    let mut svc = mc_proto::pb::Encoder::new();
    // HyperOS `ServiceInfoFrame`: field 1 = service_name, field 2 = app_name,
    // field 3 = service_data, field 4 = state (1 = online).
    svc.text(1, service_name).text(2, app_name);
    if let Some(data) = service_data {
        svc.bytes(3, data);
    }
    svc.varint(4, 1);
    svc.into_vec()
}

fn encode_trusted_device_info(
    local_name: &str,
    bundle: &IdentityCertBundle,
    notification_sync: bool,
) -> Vec<u8> {
    use sha2::{Digest as _, Sha256};

    // Fields 1 and 37 are the peer-visible device name. Fields 20 and 24 are
    // the hardware model and field 34 is the OS name; the vendor Mac payload
    // carries `MacBook`/`macOS` there, which made the phone's same-account
    // device list label a Windows host as a Mac.
    let local_name = crate::platform::effective_device_name(local_name);

    let uid_sha = Sha256::digest(bundle.user_id.as_bytes());
    let mut uid_hex = String::with_capacity(64);
    for b in uid_sha {
        let _ = write!(&mut uid_hex, "{b:02X}");
    }
    let mut full_did = format!("{:0<64}", bundle.did_short);
    full_did.truncate(64);

    let bundle_device_type = u8::try_from(bundle.device_type)
        .ok()
        .filter(|&dt| mc_proto::discovery::is_computer_device_type(dt))
        .unwrap_or_else(mc_proto::platform::lyra_device_type);
    let device_type = if notification_sync {
        u64::from(mc_proto::discovery::TYPE_PAD)
    } else {
        u64::from(bundle_device_type)
    };
    let model_name = mc_proto::platform::model_name_for_device_type(bundle_device_type);

    let mut dev = mc_proto::pb::Encoder::new();
    dev.text(1, &local_name)
        .varint(2, device_type)
        .text(3, &full_did)
        .text(4, &uid_hex)
        .varint(10, 1)
        .text(12, "6.0.456.10.fullCnRelease.0905162");
    encode_local_services(&mut dev, notification_sync);
    if let Ok(group_info) = mc_identity::account_pair::build_same_account_trusted_group_info(bundle)
    {
        dev.bytes(15, &group_info);
    }
    dev.varint(16, 1); // screen_state = 1 (on)
    if bundle_device_type == mc_proto::discovery::TYPE_PC {
        // Advertise LAN-only mediums (MEDIUM_LAN | MEDIUM_LAN1 = 384, no MEDIUM_P2P)
        // in `NetworkDevice.supported_medium` (field 21) so HyperOS MiShare does not
        // abort with `reason = 36018` (`MISHARE_P2P_CONFLICT`) when sending to `PC (4)`.
        dev.varint(21, 128 | 256);
    } else {
        dev.varint(18, 16383);
    }
    dev.text(19, "cn")
        .text(20, model_name)
        .text(23, &bundle.did_short)
        .text(24, model_name)
        .varint(26, 1)
        .varint(27, 1)
        .varint(28, 1)
        .varint(29, 1)
        .text(32, &bundle.uni_did)
        .varint(33, 1000)
        .text(34, mc_proto::platform::os_name())
        .text(37, &local_name)
        .text(39, &bundle.user_id)
        .varint(40, 1);
    dev.into_vec()
}

fn encode_local_services(dev: &mut mc_proto::pb::Encoder, notification_sync: bool) {
    dev.bytes(
        14,
        &encode_service_info_with_data("com.milink.service", "universalClipboard", Some(&[1])),
    )
    .bytes(
        14,
        &encode_service_info_with_data("pcmanager", "universalClipboard", Some(&[1])),
    )
    .bytes(
        14,
        &encode_service_info("com.miui.mishare.connectivity", "miLyraShare"),
    )
    .bytes(14, &encode_service_info("pcmanager", "miLyraShare"))
    .bytes(14, &encode_service_info("pcmanager", "miLyraShareTransfer"))
    .bytes(14, &encode_service_info("pcmanager", "miShareBasic"))
    .bytes(
        14,
        &encode_service_info_with_data(
            "com.milink.service",
            "publicMetadataVersion",
            Some(&[0, 0]),
        ),
    )
    .bytes(14, &encode_service_info("com.milink.service", "cameraP2P"))
    .bytes(14, &encode_service_info("com.milink.service", "miHandoff"))
    .bytes(
        14,
        &encode_service_info_with_data(
            "com.xiaomi.mirror",
            "cast",
            Some(&mc_mirror::wire::SYNERGY_SERVICE_DATA),
        ),
    )
    .bytes(
        14,
        &encode_service_info_with_data(
            "com.xiaomi.mirror",
            "cast-remote",
            Some(&mc_mirror::wire::SYNERGY_SERVICE_DATA),
        ),
    )
    .bytes(
        14,
        &encode_service_info_with_data(
            "com.xiaomi.mirror",
            "synergy",
            Some(&mc_mirror::wire::SYNERGY_SERVICE_DATA),
        ),
    )
    .bytes(
        14,
        &encode_service_info_with_data(
            "pcmanager",
            "synergy",
            Some(&mc_mirror::wire::SYNERGY_SERVICE_DATA),
        ),
    )
    .bytes(
        14,
        &encode_service_info("com.milink.service", "distributedHardware"),
    )
    .bytes(
        14,
        &encode_service_info("com.xiaomi.trustservice", "mitrustservice"),
    );
    if notification_sync {
        dev.bytes(
            14,
            &encode_service_info_with_data(
                mc_core::notification::SERVICE_APP_NOTIFICATION_TRANS,
                mc_core::notification::SERVICE_NAME_NOTIFICATION_TRANS,
                Some(&mc_core::notification::SERVICE_DATA_NOTIFICATION_TRANS),
            ),
        );
    }
}

fn authenticate_primary_link(
    primary: &mut PrimaryClient,
    peer_hello: &Hello,
    tx: u64,
    sequences: (u64, u64),
    identity_bundle: Option<&IdentityCertBundle>,
    deadline: Instant,
    stop: Option<&AtomicBool>,
) -> Result<RecordKey, Box<dyn std::error::Error>> {
    ensure_not_cancelled(stop)?;
    let (local_seq, peer_seq) = sequences;
    let mut request_status = true;
    if let Some(bundle) = identity_bundle
        && peer_hello
            .device
            .account_hash
            .eq_ignore_ascii_case(&bundle.uid_hash_hex)
    {
        let (mut flow, notify) =
            AccountPairFlow::start(bundle, tx, local_seq, u8::try_from(peer_seq).unwrap_or(1))?;
        primary.send(&notify)?;
        println!(
            "-> account pair client notify (uid_hash {})",
            bundle.uid_hash_hex
        );

        loop {
            let ann = primary.wait_until_with_stop(deadline, stop, |msg| {
                if msg.kind != Some(announce::KIND) {
                    return None;
                }
                let ann = Announcement::parse(&msg.bytes).ok()?;
                flow.accepts(&ann).then_some(ann)
            })?;
            match flow.advance(&ann)? {
                AccountPairStep::Pending => {}
                AccountPairStep::Reply(bytes) => {
                    primary.send(&bytes)?;
                    println!("-> account pair client finished");
                }
                AccountPairStep::Authorized { key, peer_did } => {
                    println!(
                        "<- same-account mutual auth succeeded (trust_level = 10, peer did {peer_did})"
                    );
                    return Ok(*key);
                }
                AccountPairStep::Rejected {
                    code,
                    stage: AccountPairRejectStage::ServerNotify,
                } => {
                    println!("<- peer returned auth status {code}; falling back to key agreement");
                    request_status = false;
                    break;
                }
                AccountPairStep::Rejected {
                    code,
                    stage: AccountPairRejectStage::ServerFinished,
                } => {
                    return Err(format!(
                        "peer rejected AccountPairHandshake ClientFinished with alert status {code}"
                    )
                    .into());
                }
            }
        }
    }

    if request_status {
        primary.send(&announce::build_file_status_request(tx))?;
        let status_code = primary.wait_until_with_stop(deadline, stop, |msg| {
            if msg.kind != Some(announce::KIND) {
                return None;
            }
            let ann = Announcement::parse(&msg.bytes).ok()?;
            if ann.sent_at != tx {
                return None;
            }
            match ann.file_auth_response {
                Some(FileAuthResponse::Status(code)) => Some(code),
                _ => None,
            }
        })?;
        println!("<- peer auth status {status_code}");
    }

    let local_key = DeviceKey::generate();
    let mut auth_random = [0_u8; 32];
    fill_random(&mut auth_random)?;
    primary.send(&announce::build_file_key_request(
        &auth_random,
        &local_key.public_point(),
        tx,
    ))?;
    let peer_key_material = primary.wait_until_with_stop(deadline, stop, |msg| {
        if msg.kind != Some(announce::KIND) {
            return None;
        }
        let ann = Announcement::parse(&msg.bytes).ok()?;
        if ann.sent_at != tx {
            return None;
        }
        match ann.file_auth_response {
            Some(FileAuthResponse::Key(km)) => Some(km),
            _ => None,
        }
    })?;
    let record_key = RecordKey::finish_initiator(&local_key, &auth_random, &peer_key_material)?;
    println!("<- logical record key established");
    Ok(record_key)
}

type NegotiatedServiceChannel = (
    PrimaryClient,
    ChannelClient,
    Hello,
    u64,
    Option<MeshSession>,
);

#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn negotiate_service_channel(
    identity: DidShort,
    name: &str,
    peer: SocketAddr,
    service_name: &str,
    identity_bundle: Option<&IdentityCertBundle>,
    deadline: Instant,
    stop: Option<&AtomicBool>,
    attach_mesh: bool,
) -> Result<NegotiatedServiceChannel, Box<dyn std::error::Error>> {
    ensure_not_cancelled(stop)?;
    let started = Instant::now();
    let mut primary = PrimaryClient::open(peer, started)?;
    let account_hash = identity_bundle.map_or("0000", |b| b.uid_hash_hex.as_str());
    let hello =
        HelloRole::Initiator.build_for_bundle(identity, name, account_hash, identity_bundle);
    primary.send(&hello.to_bytes())?;

    let peer_hello = primary.wait_until_with_stop(deadline, stop, |msg| {
        let h = Hello::parse(&msg.bytes).ok()?;
        (h.role == 2 && h.body_field == 4).then_some(h)
    })?;

    let uid_feature = identity_bundle
        .filter(|b| {
            peer_hello
                .device
                .account_hash
                .eq_ignore_ascii_case(&b.uid_hash_hex)
        })
        .map(|b| mc_identity::account_pair::build_uid_feature(&b.user_id));

    // The caller pauses the receiver Mesh before opening a mirror/camera.
    // Registering this primary as the single computer-type `00150323` endpoint
    // is required for HyperOS to accept mirror synergy and lets the mirror
    // session itself carry UniversalClipboard traffic.
    let mut local_seq = 1_u64;
    let mut shared_mesh = None;
    if attach_mesh
        && let Some(bundle) = identity_bundle
        && let Some(feature) = uid_feature.as_deref()
    {
        match sync_computer_device_info_on_primary(
            &mut primary,
            &peer_hello,
            name,
            bundle,
            feature,
            deadline,
            stop,
        ) {
            Ok(mesh) => shared_mesh = Some(mesh),
            Err(err) => {
                eprintln!("-> mirror pre-cast 00150323 computer sync skipped: {err}");
            }
        }
        local_seq = 2;
    }

    let trust_level = if uid_feature.is_some() {
        announce::TRUST_LEVEL_SAME_ACCOUNT
    } else {
        announce::TRUST_LEVEL_EVERY_ONE
    };
    let tx = random_tx_id()?;
    primary.send(&announce::build_service_offer_with_seq(
        service_name,
        trust_level,
        uid_feature.as_deref(),
        tx,
        local_seq,
    ))?;
    let peer_seq = primary.wait_until_with_stop(deadline, stop, |msg| {
        if msg.kind != Some(announce::KIND) {
            return None;
        }
        let ann = Announcement::parse(&msg.bytes).ok()?;
        (ann.sent_at == tx && ann.category == 5).then_some(ann.sequence)
    })?;

    let record_key = authenticate_primary_link(
        &mut primary,
        &peer_hello,
        tx,
        (local_seq, peer_seq),
        identity_bundle,
        deadline,
        stop,
    )?;

    let mut transport_key_bytes = [0_u8; 32];
    let mut channel_random = [0_u8; 32];
    fill_random(&mut transport_key_bytes)?;
    fill_random(&mut channel_random)?;
    let port_request = PortRequest {
        peer_channel: LOCAL_CHANNEL_ID,
        transport_key: transport_key_bytes,
        initiator_random: channel_random.to_vec(),
    };
    let private_data = if service_name.starts_with("com.xiaomi.mirror:") {
        port_request.to_user_info_with_system_data(
            0,
            USER_INFO_PLATFORM_MACOS,
            USER_INFO_APP_ID,
            &USER_INFO_SYSTEM_DATA,
        )
    } else {
        port_request.to_user_info_with_app(0, USER_INFO_PLATFORM_DESKTOP, USER_INFO_APP_ID)
    };
    let logi_req = ConnectionRequest {
        service: service_name.to_owned(),
        private_data,
    }
    .encode();
    primary.send(&announce::wrap_protected_with_seq(
        tx,
        &record_key.seal(&logi_req)?,
        local_seq,
        peer_seq,
    ))?;

    let logi_status = primary.wait_until_with_stop(deadline, stop, |msg| {
        if msg.kind != Some(announce::KIND) {
            return None;
        }
        let ann = Announcement::parse(&msg.bytes).ok()?;
        if ann.sent_at != tx {
            return None;
        }
        let body = ann.protected_body.as_deref()?;
        let plain = record_key.open(body).ok()?;
        let (status, _) = logical::connection_response_status(&plain).ok()?;
        Some(status)
    })?;
    if logi_status != 0 {
        return Err(
            format!("peer rejected {service_name} connection (status {logi_status})").into(),
        );
    }

    primary.send(&announce::wrap_protected_with_seq(
        tx,
        &record_key.seal(&logical::response_ack(0))?,
        local_seq,
        peer_seq,
    ))?;
    let port_response = primary.wait_until_with_stop(deadline, stop, |msg| {
        if msg.kind != Some(KIND_ENCRYPTED) {
            return None;
        }
        let (env, _) = Envelope::parse(&msg.bytes).ok()?;
        let payload = decode_kind41_payload(&record_key, &env.body).ok()?;
        PortResponse::decode(&payload).ok()
    })?;

    let channel_addr = SocketAddr::new(peer.ip(), port_response.local_port);
    let transport_key = RecordKey::new(&transport_key_bytes);
    let mut channel = ChannelClient::open(channel_addr, transport_key, started)?;
    let negotiation = SocketNegotiation {
        target_channel: port_response.local_channel,
        sync_send: true,
        mtu: DEFAULT_CHANNEL_MTU,
    }
    .encode();
    channel.send_plain(&negotiation)?;

    while Instant::now() < deadline {
        ensure_not_cancelled(stop)?;
        primary.tick_and_queue()?;
        for raw in channel.poll_raw()? {
            if let Some(mtu) = decode_negotiation_mtu(&raw) {
                channel.set_mtu(mtu);
                return Ok((primary, channel, peer_hello, tx, shared_mesh));
            }
        }
    }
    Err("timed out waiting for secondary channel negotiation response".into())
}

#[allow(clippy::too_many_lines)]
fn sync_computer_device_info_on_primary(
    primary: &mut PrimaryClient,
    peer_hello: &Hello,
    local_name: &str,
    bundle: &IdentityCertBundle,
    uid_feature: &[u8],
    deadline: Instant,
    stop: Option<&AtomicBool>,
) -> Result<MeshSession, Box<dyn std::error::Error>> {
    let local_seq = 1_u64;
    let tx = random_tx_id()?;
    primary.send(&announce::build_service_offer_with_seq(
        SERVICE_LYRA_MESH,
        announce::TRUST_LEVEL_SAME_ACCOUNT,
        Some(uid_feature),
        tx,
        local_seq,
    ))?;
    let peer_seq = primary.wait_until_with_stop(deadline, stop, |msg| {
        if msg.kind != Some(announce::KIND) {
            return None;
        }
        let ann = Announcement::parse(&msg.bytes).ok()?;
        (ann.sent_at == tx && ann.category == 5).then_some(ann.sequence)
    })?;
    let record_key = authenticate_primary_link(
        primary,
        peer_hello,
        tx,
        (local_seq, peer_seq),
        Some(bundle),
        deadline,
        stop,
    )?;
    let logi_req = ConnectionRequest {
        service: SERVICE_LYRA_MESH.to_owned(),
        private_data: Vec::new(),
    }
    .encode_with_confirm(false);
    primary.send(&announce::wrap_protected_with_seq(
        tx,
        &record_key.seal(&logi_req)?,
        local_seq,
        peer_seq,
    ))?;
    let status = primary.wait_until_with_stop(deadline, stop, |msg| {
        if msg.kind != Some(announce::KIND) {
            return None;
        }
        let ann = Announcement::parse(&msg.bytes).ok()?;
        if ann.sent_at != tx {
            return None;
        }
        let body = ann.protected_body.as_deref()?;
        let plain = record_key.open(body).ok()?;
        let (status, _) = logical::connection_response_status(&plain).ok()?;
        Some(status)
    })?;
    if status != 0 {
        return Err(format!("00150323 rejected with status {status}").into());
    }
    primary.send(&announce::wrap_protected_with_seq(
        tx,
        &record_key.seal(&logical::response_ack(0))?,
        local_seq,
        peer_seq,
    ))?;
    let peer_seq_byte = u8::try_from(peer_seq).unwrap_or(1);
    // Evict any cached notification-sync entry even when the previous receiver
    // worker is no longer alive to send its own DEVICE_OFFLINE (for example
    // after an app restart or an unanswered Mesh reconnect). HyperOS keeps
    // the old TYPE_PAD until this explicit offline transition arrives.
    let offline = build_mesh_offline_notify_frame(local_name, bundle);
    let mut off_body = vec![peer_seq_byte, 1];
    off_body.extend_from_slice(&record_key.seal(&offline)?);
    let off_packet = Envelope::new(KIND_ENCRYPTED, off_body).to_vec();
    primary.send(&off_packet)?;
    println!(
        "-> mirror pre-cast 00150323 sent OfflineNotify (peer_seq={peer_seq_byte}, {} bytes)",
        offline.len()
    );
    let off_wait = deadline.min(Instant::now() + Duration::from_millis(30));
    while Instant::now() < off_wait {
        ensure_not_cancelled(stop)?;
        let _ = primary.tick_and_queue();
        std::thread::sleep(Duration::from_millis(5));
    }

    let sync = build_mesh_sync_frame_with_options(local_name, bundle, false);
    let mut body = vec![peer_seq_byte, 1];
    body.extend_from_slice(&record_key.seal(&sync)?);
    let packet = Envelope::new(KIND_ENCRYPTED, body).to_vec();
    primary.send(&packet)?;
    println!(
        "-> mirror pre-cast 00150323 sent SyncFrame (device_type={}, peer_seq={peer_seq_byte}, {} bytes)",
        bundle.device_type,
        sync.len()
    );
    let reply_deadline = deadline.min(Instant::now() + Duration::from_millis(200));
    let _ = primary.wait_until_with_stop(reply_deadline, stop, |msg| {
        if msg.kind != Some(KIND_ENCRYPTED) {
            return None;
        }
        let (env, _) = Envelope::parse(&msg.bytes).ok()?;
        let plain = decode_kind41_payload(&record_key, &env.body).ok()?;
        (plain.first().copied() == Some(0)).then_some(())
    });
    Ok(MeshSession {
        stage: MeshStage::Protected {
            tx,
            peer_seq: peer_seq_byte,
            key: Box::new(record_key),
            response_sent: true,
            // The phone accepted the logical 00150323 request and we sent
            // SyncFrame on the same key. Keep this key on the cast primary so
            // MessageCenter clipboard traffic uses the registration that is
            // already open instead of waiting for a second offer.
            synced: true,
        },
        peer_did: peer_hello.device.device_id.clone(),
    })
}

/// Streams files dropped onto a `LiveScreen` mirror window over a secondary UDP/KCP
/// `com.xiaomi.mirror:synergy` channel already negotiated on the mirror primary link.
///
/// Uses `micont::channel` `ChannelPayload::StreamEvent` (selector 2) and
/// `ChannelPayload::StreamData` (selector 3), matching `HyperConnectSDK::SendTask::sendFile`
/// and `micontinuity_sdk::ChannelImplBySocket::SendFile`.
pub(crate) fn stream_synergy_files_on_channel(
    peer_ip: std::net::IpAddr,
    local_port: u16,
    local_channel: u32,
    transport_key_bytes: [u8; 32],
    session_id: u64,
    paths: &[PathBuf],
    on_event: impl Fn(crate::receive_probe::SynergyEvent),
) {
    let mut prepared = Vec::with_capacity(paths.len());
    for path in paths {
        let meta = match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() => meta,
            Ok(_) => continue,
            Err(err) => {
                on_event(crate::receive_probe::SynergyEvent::SendFailed {
                    session_id,
                    filename: path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file")
                        .to_owned(),
                    error: format!("无法读取文件: {err}"),
                });
                return;
            }
        };
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("file")
            .to_owned();
        prepared.push((path.clone(), filename, meta.len()));
    }
    if prepared.is_empty() {
        return;
    }

    let first_name = prepared[0].1.clone();
    if let Err(err) = stream_synergy_files_on_channel_inner(
        peer_ip,
        local_port,
        local_channel,
        transport_key_bytes,
        session_id,
        &prepared,
        &on_event,
    ) {
        eprintln!("-> synergy outbound data transfer failed (session={session_id}): {err}");
        on_event(crate::receive_probe::SynergyEvent::SendFailed {
            session_id,
            filename: first_name,
            error: err.to_string(),
        });
    }
}

#[allow(clippy::too_many_lines)]
fn stream_synergy_files_on_channel_inner(
    peer_ip: std::net::IpAddr,
    local_port: u16,
    local_channel: u32,
    transport_key_bytes: [u8; 32],
    session_id: u64,
    files: &[(PathBuf, String, u64)],
    on_event: &impl Fn(crate::receive_probe::SynergyEvent),
) -> Result<(), Box<dyn std::error::Error>> {
    let started = Instant::now();
    let handshake_deadline = started + Duration::from_secs(15);
    let transfer_deadline = started + Duration::from_secs(300);

    let channel_addr = SocketAddr::new(peer_ip, local_port);
    let transport_key = RecordKey::new(&transport_key_bytes);
    let mut channel = ChannelClient::open(channel_addr, transport_key, started)?;
    let negotiation = SocketNegotiation {
        target_channel: local_channel,
        sync_send: true,
        mtu: DEFAULT_CHANNEL_MTU,
    }
    .encode();
    channel.send_plain(&negotiation)?;

    let mut neg_acked = false;
    while !neg_acked {
        if Instant::now() >= handshake_deadline {
            return Err("等待手机协同通道协商响应超时".into());
        }
        for raw in channel.poll_raw()? {
            if let Some(mtu) = decode_negotiation_mtu(&raw) {
                channel.set_mtu(mtu);
                neg_acked = true;
                break;
            }
        }
    }
    println!(
        "<- synergy channel {} negotiated on UDP {} (mtu={})",
        local_channel, local_port, channel.peer_mtu
    );

    let total_count = files.len();
    let tag = crate::receive_probe::format_synergy_tag(session_id, total_count);
    let chunk_cap = channel
        .peer_mtu
        .saturating_sub(128)
        .clamp(1024, STREAM_DATA_CHUNK_LEN);
    let mut chunk_buf = vec![0_u8; chunk_cap];

    for (index, (path, filename, file_size)) in files.iter().enumerate() {
        let send_id = i32::try_from(index + 1)?;
        let total_length = i64::try_from(*file_size)?;
        let offer = ChannelPayload::StreamEvent {
            send_id,
            event_type: StreamEventType::StreamSend,
            meta: Some(StreamSendMeta {
                total_length,
                file_name: filename.clone(),
                content_type: "application/octet-stream".to_owned(),
                tag: tag.clone(),
            }),
        };
        channel.send_channel_payload(&offer)?;
        println!(
            "-> synergy StreamEvent(StreamSend) id={send_id} ({filename:?}, {file_size} bytes, session={session_id})"
        );

        let accepted = channel.wait_stream_event(send_id, transfer_deadline)?;
        match accepted {
            StreamEventType::Accepted => {}
            StreamEventType::Failed => {
                return Err(format!("手机拒绝接收协同文件 {filename}").into());
            }
            StreamEventType::Cancel => {
                return Err(format!("手机已取消接收协同文件 {filename}").into());
            }
            other => {
                return Err(
                    format!("协同文件 {filename} 收到意外事件 {other:?}（期望 Accepted）").into(),
                );
            }
        }
        println!("<- synergy StreamEvent(Accepted) id={send_id} ({filename:?})");

        let mut file = File::open(path)?;
        let mut offset: i64 = 0;
        loop {
            let n = file.read(&mut chunk_buf)?;
            if n == 0 {
                break;
            }
            let length = i32::try_from(n)?;
            let data = ChannelPayload::StreamData {
                send_id,
                offset,
                length,
                payload: chunk_buf[..n].to_vec(),
            };
            channel.send_channel_payload(&data)?;
            offset += i64::from(length);
            channel.drain_synergy_acks(send_id, transfer_deadline)?;
        }

        let eof = ChannelPayload::StreamData {
            send_id,
            offset,
            length: 0,
            payload: Vec::new(),
        };
        channel.send_channel_payload(&eof)?;
        println!("-> synergy StreamData EOF id={send_id} ({filename:?}, {offset} bytes sent)");

        let result = channel.wait_stream_event(send_id, transfer_deadline)?;
        match result {
            StreamEventType::Succeeded => {
                println!(
                    "<- synergy StreamEvent(Succeeded) id={send_id} ({filename:?}, {offset} bytes)"
                );
                on_event(crate::receive_probe::SynergyEvent::FileSent {
                    session_id,
                    filename: filename.clone(),
                    bytes: u64::try_from(offset).unwrap_or(*file_size),
                });
            }
            StreamEventType::Failed => {
                return Err(format!("手机协同接收失败: {filename}").into());
            }
            StreamEventType::Cancel => {
                return Err(format!("手机已取消协同接收: {filename}").into());
            }
            other => {
                return Err(format!("协同文件 {filename} 收到意外完成事件 {other:?}").into());
            }
        }
    }

    Ok(())
}

fn decode_negotiation_mtu(raw: &[u8]) -> Option<u32> {
    SocketNegotiationResponse::decode(raw)
        .map(|resp| resp.mtu)
        .or_else(|| SocketNegotiation::decode(raw).map(|neg| neg.mtu))
}

pub(crate) struct PrimaryClient {
    pub(crate) socket: UdpSocket,
    pub(crate) peer: SocketAddr,
    pub(crate) endpoint: Endpoint,
    pub(crate) started: Instant,
    pub(crate) queued: Vec<Message>,
    pub(crate) last_rx: Instant,
    pub(crate) last_ping: Instant,
}

impl PrimaryClient {
    pub(crate) fn open(peer: SocketAddr, started: Instant) -> io::Result<Self> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        socket.set_read_timeout(Some(POLL_INTERVAL))?;
        let now = Instant::now();
        Ok(Self {
            socket,
            peer,
            endpoint: Endpoint::new(),
            started,
            queued: Vec::new(),
            last_rx: now,
            last_ping: now,
        })
    }

    pub(crate) fn send_keepalive_ping(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let own = self.endpoint.take_counter();
        let ping = Endpoint::keepalive_envelope(&Endpoint::build_ping(own));
        self.send(&ping)?;
        self.last_ping = Instant::now();
        Ok(())
    }

    pub(crate) fn take_queued(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.queued)
    }

    fn tick_and_queue(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let msgs = self.tick()?;
        self.queued.extend(msgs);
        Ok(())
    }

    pub(crate) fn send(&mut self, bytes: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
        let now = super::link_tick(self.started);
        for dgram in self.endpoint.send_datagrams(bytes, now)? {
            send_udp(&self.socket, &dgram, self.peer)?;
        }
        Ok(())
    }

    /// Drains every queued UDP datagram on a non-blocking primary socket,
    /// ACKs KCP segments, replies to keepalive pings with v5 Pongs, and buffers
    /// any other application messages in `self.queued`.
    fn pump_keepalive_nonblocking(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let now = super::link_tick(self.started);
        for dgram in self.endpoint.flush_datagrams(now)? {
            send_udp(&self.socket, &dgram, self.peer)?;
        }
        let mut buf = [0_u8; 4096];
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((len, from)) if from == self.peer => {
                    self.last_rx = Instant::now();
                    let messages = self.endpoint.receive(&buf[..len], now)?;
                    for dgram in self.endpoint.flush_datagrams(now)? {
                        send_udp(&self.socket, &dgram, self.peer)?;
                    }
                    for msg in messages {
                        if let Some(keepalive) = msg.keepalive_body()
                            && let Some(counter) = keepalive_request_counter(&keepalive)
                        {
                            let own = self.endpoint.take_counter();
                            let pong = Endpoint::keepalive_envelope(&Endpoint::build_pong_v5(
                                own, counter,
                            ));
                            self.send(&pong)?;
                        } else {
                            self.queued.push(msg);
                        }
                    }
                }
                Ok(_) => {}
                Err(error) if crate::udp_recv_error_is_benign(&error) => break,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    pub(crate) fn tick(&mut self) -> Result<Vec<Message>, Box<dyn std::error::Error>> {
        let now = super::link_tick(self.started);
        for dgram in self.endpoint.flush_datagrams(now)? {
            send_udp(&self.socket, &dgram, self.peer)?;
        }
        let mut out = Vec::new();
        let mut buf = [0_u8; 4096];
        match self.socket.recv_from(&mut buf) {
            Ok((len, from)) if from == self.peer => {
                self.last_rx = Instant::now();
                let messages = self.endpoint.receive(&buf[..len], now)?;
                for dgram in self.endpoint.flush_datagrams(now)? {
                    send_udp(&self.socket, &dgram, self.peer)?;
                }
                for msg in messages {
                    if let Some(keepalive) = msg.keepalive_body()
                        && let Some(counter) = keepalive_request_counter(&keepalive)
                    {
                        let own = self.endpoint.take_counter();
                        let pong =
                            Endpoint::keepalive_envelope(&Endpoint::build_pong_v5(own, counter));
                        self.send(&pong)?;
                    } else {
                        out.push(msg);
                    }
                }
            }
            Ok(_) => {}
            Err(error) if crate::udp_recv_error_is_benign(&error) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(out)
    }

    fn wait_until<T>(
        &mut self,
        deadline: Instant,
        matcher: impl FnMut(&Message) -> Option<T>,
    ) -> Result<T, Box<dyn std::error::Error>> {
        self.wait_until_with_stop(deadline, None, matcher)
    }

    fn wait_until_with_stop<T>(
        &mut self,
        deadline: Instant,
        stop: Option<&AtomicBool>,
        mut matcher: impl FnMut(&Message) -> Option<T>,
    ) -> Result<T, Box<dyn std::error::Error>> {
        while Instant::now() < deadline {
            ensure_not_cancelled(stop)?;
            let mut iter = self.tick()?.into_iter();
            while let Some(msg) = iter.next() {
                if let Some(found) = matcher(&msg) {
                    self.queued.extend(iter);
                    return Ok(found);
                }
                self.queued.push(msg);
            }
        }
        ensure_not_cancelled(stop)?;
        Err("timed out waiting for response on primary Lyra link".into())
    }
}

pub(crate) struct ChannelClient {
    pub(crate) socket: UdpSocket,
    pub(crate) peer: SocketAddr,
    pub(crate) endpoint: Endpoint,
    pub(crate) transport_key: RecordKey,
    pub(crate) peer_mtu: usize,
    pub(crate) reassembler: FragmentReassembler,
    pub(crate) byte_stream: ByteStreamReassembler,
    pub(crate) started: Instant,
}

impl ChannelClient {
    pub(crate) fn open(
        peer: SocketAddr,
        transport_key: RecordKey,
        started: Instant,
    ) -> io::Result<Self> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        socket.set_read_timeout(Some(POLL_INTERVAL))?;
        Ok(Self {
            socket,
            peer,
            endpoint: Endpoint::new(),
            transport_key,
            peer_mtu: usize::try_from(DEFAULT_CHANNEL_MTU).unwrap_or(65_280),
            reassembler: FragmentReassembler::new(),
            byte_stream: ByteStreamReassembler::new(),
            started,
        })
    }

    /// Switches this channel socket between blocking and non-blocking receive.
    ///
    /// The camera pump drains all queued packets in one turn; a blocking
    /// socket would add a full poll interval of dead time to every frame.
    pub(crate) fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.socket.set_nonblocking(nonblocking)
    }

    fn set_mtu(&mut self, mtu: u32) {
        self.peer_mtu = usize::try_from(mtu).unwrap_or(65_280).clamp(1024, 65_000);
    }

    fn send_plain(&mut self, bytes: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
        let now = super::link_tick(self.started);
        for dgram in self.endpoint.send_datagrams(bytes, now)? {
            send_udp(&self.socket, &dgram, self.peer)?;
        }
        Ok(())
    }

    fn send_channel_frame(&mut self, cf: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
        let now = super::link_tick(self.started);
        if cf.len() + 32 <= self.peer_mtu.min(usize::from(u16::MAX)) {
            let outer = socket_crypto::seal(&self.transport_key, cf)?;
            for dgram in self.endpoint.send_datagrams(&outer, now)? {
                send_udp(&self.socket, &dgram, self.peer)?;
            }
        } else {
            let fragments =
                socket_crypto::seal_channel_fragments(&self.transport_key, cf, self.peer_mtu)?;
            for frag in fragments {
                for dgram in self.endpoint.send_datagrams(&frag, now)? {
                    send_udp(&self.socket, &dgram, self.peer)?;
                }
            }
        }
        Ok(())
    }

    fn send_message(
        &mut self,
        message_type: u16,
        payload: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let cf = ChannelPayload::Message {
            payload: payload.to_vec(),
            message_type,
        }
        .encode();
        self.send_channel_frame(&cf)
    }

    pub(crate) fn send_express(
        &mut self,
        express_bytes: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let cf = ChannelPayload::Bytes(express_bytes.to_vec()).encode();
        self.send_channel_frame(&cf)
    }

    fn send_channel_payload(
        &mut self,
        payload: &ChannelPayload,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let cf = payload.encode();
        self.send_channel_frame(&cf)
    }

    fn send_byte_stream(
        &mut self,
        sn: i32,
        payload: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        for chunk in ByteStreamChunk::encode_all(sn, payload) {
            self.send_express(&chunk)?;
        }
        Ok(())
    }

    /// Flushes any pending KCP timers/ACKs on this channel without draining
    /// incoming application payloads.
    fn flush_kcp(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let now = super::link_tick(self.started);
        for dgram in self.endpoint.flush_datagrams(now)? {
            send_udp(&self.socket, &dgram, self.peer)?;
        }
        Ok(())
    }

    pub(crate) fn poll_raw(&mut self) -> Result<Vec<Vec<u8>>, Box<dyn std::error::Error>> {
        let now = super::link_tick(self.started);
        for dgram in self.endpoint.flush_datagrams(now)? {
            send_udp(&self.socket, &dgram, self.peer)?;
        }
        let mut out = Vec::new();
        let mut buf = [0_u8; 4096];
        match self.socket.recv_from(&mut buf) {
            Ok((len, from)) if from == self.peer => {
                for msg in self.endpoint.receive(&buf[..len], now)? {
                    out.push(msg.bytes);
                }
                for dgram in self.endpoint.flush_datagrams(now)? {
                    send_udp(&self.socket, &dgram, self.peer)?;
                }
            }
            Ok(_) => {}
            Err(error) if crate::udp_recv_error_is_benign(&error) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(out)
    }

    /// Drains every datagram already queued on a non-blocking channel socket.
    pub(crate) fn poll_raw_batch(&mut self) -> Result<Vec<Vec<u8>>, Box<dyn std::error::Error>> {
        let now = super::link_tick(self.started);
        for dgram in self.endpoint.flush_datagrams(now)? {
            send_udp(&self.socket, &dgram, self.peer)?;
        }
        let mut out = Vec::new();
        let mut buf = [0_u8; 4096];
        loop {
            match self.socket.recv_from(&mut buf) {
                Ok((len, from)) if from == self.peer => {
                    for msg in self.endpoint.receive(&buf[..len], now)? {
                        out.push(msg.bytes);
                    }
                }
                Ok(_) => {}
                Err(error) if crate::udp_recv_error_is_benign(&error) => break,
                Err(error) => return Err(error.into()),
            }
        }
        for dgram in self.endpoint.flush_datagrams(now)? {
            send_udp(&self.socket, &dgram, self.peer)?;
        }
        Ok(out)
    }

    pub(crate) fn decode_channel_payload(
        &mut self,
        raw: &[u8],
    ) -> Result<Option<ChannelPayload>, Box<dyn std::error::Error>> {
        let channel_bytes = if raw.get(..2) == Some(&[0x81, 0x04]) {
            socket_crypto::open(&self.transport_key, raw)?
        } else if raw.first() == Some(&0x82) {
            let frag = socket_crypto::open_channel_fragment(&self.transport_key, raw)?;
            let Some(assembled) = self.reassembler.push(frag)? else {
                return Ok(None);
            };
            assembled
        } else {
            eprintln!(
                "<- secondary channel non-encrypted frame ({} bytes, hex {:02x?})",
                raw.len(),
                &raw[..raw.len().min(64)]
            );
            return Ok(None);
        };
        Ok(ChannelPayload::decode(&channel_bytes))
    }

    fn decode_express_bytes(
        &mut self,
        raw: &[u8],
    ) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error>> {
        match self.decode_channel_payload(raw)? {
            Some(ChannelPayload::Bytes(bytes)) => Ok(Some(bytes)),
            _ => Ok(None),
        }
    }

    fn wait_express<T>(
        &mut self,
        primary: &mut PrimaryClient,
        deadline: Instant,
        mut matcher: impl FnMut(ExpressFrame<'_>) -> Option<T>,
    ) -> Result<T, Box<dyn std::error::Error>> {
        while Instant::now() < deadline {
            let _ = primary.tick()?;
            for raw in self.poll_raw()? {
                if let Some(express_bytes) = self.decode_express_bytes(&raw)?
                    && let Ok(frame) = ExpressFrame::decode(&express_bytes)
                    && let Some(found) = matcher(frame)
                {
                    return Ok(found);
                }
            }
        }
        Err("timed out waiting for Express control frame".into())
    }

    fn wait_stream_event(
        &mut self,
        expected_send_id: i32,
        deadline: Instant,
    ) -> Result<StreamEventType, Box<dyn std::error::Error>> {
        while Instant::now() < deadline {
            for raw in self.poll_raw()? {
                if let Some(ChannelPayload::StreamEvent {
                    send_id,
                    event_type,
                    ..
                }) = self.decode_channel_payload(&raw)?
                    && send_id == expected_send_id
                {
                    return Ok(event_type);
                }
            }
        }
        Err("等待手机协同传输状态响应超时".into())
    }

    fn drain_synergy_acks(
        &mut self,
        expected_send_id: i32,
        deadline: Instant,
    ) -> Result<(), Box<dyn std::error::Error>> {
        while self.endpoint.has_pending_work() {
            if Instant::now() >= deadline {
                return Err("协同传输等待对端确认超时".into());
            }
            for raw in self.poll_raw()? {
                if let Some(ChannelPayload::StreamEvent {
                    send_id,
                    event_type,
                    ..
                }) = self.decode_channel_payload(&raw)?
                    && send_id == expected_send_id
                    && matches!(
                        event_type,
                        StreamEventType::Failed | StreamEventType::Cancel
                    )
                {
                    return Err(format!("手机中止了协同传输 ({event_type:?})").into());
                }
            }
        }
        Ok(())
    }

    fn wait_file_protocol<T>(
        &mut self,
        primary: &mut PrimaryClient,
        deadline: Instant,
        mut matcher: impl FnMut(&FileSendProtocol) -> Option<T>,
    ) -> Result<T, Box<dyn std::error::Error>> {
        while Instant::now() < deadline {
            let _ = primary.tick()?;
            for raw in self.poll_raw()? {
                if let Some(express_bytes) = self.decode_express_bytes(&raw)?
                    && let Ok(frame) = ExpressFrame::decode(&express_bytes)
                    && frame.selector == SELECTOR_BYTE_STREAM
                    && let Ok(chunk) = ByteStreamChunk::decode(frame)
                    && let Some((_, assembled)) = self.byte_stream.push(&chunk)?
                    && let Ok(proto) = FileSendProtocol::decode(&assembled)
                    && let Some(found) = matcher(&proto)
                {
                    return Ok(found);
                }
            }
        }
        Err("timed out waiting for FileSendProtocol message".into())
    }
}

/// Sends one UDP datagram while tolerating the transient reset Windows may
/// report after a previous datagram reached a retired peer port.
///
/// Reliable native links retransmit an unacknowledged message on a later tick,
/// so discarding the single failed `send_to` is safe. Other socket errors still
/// propagate instead of being hidden.
fn send_udp(socket: &UdpSocket, bytes: &[u8], peer: SocketAddr) -> io::Result<()> {
    match socket.send_to(bytes, peer) {
        Ok(_) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::Interrupted
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn decode_kind41_payload(
    record_key: &RecordKey,
    body: &[u8],
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    if body.len() <= 2 {
        return Err("kind-41 body too short".into());
    }
    if body[1] == 0 {
        Ok(body[2..].to_vec())
    } else {
        Ok(record_key.open(&body[2..])?)
    }
}

pub(crate) fn fill_random(dest: &mut [u8]) -> io::Result<()> {
    SystemRandom::new()
        .fill(dest)
        .map_err(|_| io::Error::other("system CSPRNG failed"))
}

pub(crate) fn random_tx_id() -> io::Result<u64> {
    let mut bytes = [0_u8; 4];
    fill_random(&mut bytes)?;
    let raw = u32::from_be_bytes(bytes) & 0x7fff_ffff;
    Ok(u64::from(raw.max(1)))
}

fn random_uuid() -> io::Result<String> {
    let mut b = [0_u8; 16];
    fill_random(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant
    let mut out = String::with_capacity(36);
    for (i, byte) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        let _ = write!(&mut out, "{byte:02X}");
    }
    Ok(out)
}

fn guess_mime(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("heic" | "heif") => "image/heic",
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("pdf") => "application/pdf",
        Some("doc") => "application/msword",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xls") => "application/vnd.ms-excel",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("ppt") => "application/vnd.ms-powerpoint",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("txt" | "log" | "md") => "text/plain",
        Some("json") => "application/json",
        Some("zip") => "application/zip",
        Some("apk") => "application/vnd.android.package-archive",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::receive_probe::{self, OfferMode, ReceiveOptions};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn native_sender_and_native_receiver_transfer_multiple_files_over_real_sockets() {
        let root = std::env::temp_dir().join(format!("mcl-native-bidir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let inbox_dir = root.join("inbox");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&inbox_dir).unwrap();

        let photo_bytes: Vec<u8> = (0..(180 * 1024))
            .map(|i| u8::try_from((i * 41 + 13) % 251).unwrap())
            .collect();
        let note_bytes = b"Hello Xiaomi 16 from independent Rust mcl!\n".to_vec();
        let photo_path = src_dir.join("holiday.jpg");
        let note_path = src_dir.join("note.txt");
        std::fs::write(&photo_path, &photo_bytes).unwrap();
        std::fs::write(&note_path, &note_bytes).unwrap();

        // Bind a real native receiver socket on localhost (no mDNS needed in unit test).
        let recv_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        recv_sock
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let recv_addr = recv_sock.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let inbox_clone = inbox_dir.clone();

        let receiver_handle = std::thread::spawn(move || {
            let options = ReceiveOptions {
                template: None,
                identity: DidShort::parse("AABBCCDD").unwrap(),
                name: "Test Receiver",
                phone: None,
                port: 0,
                duration: Some(Duration::from_secs(15)),
                offer_mode: OfferMode::ReceiveFiles,
                inbox_dir: inbox_clone,
                auto_accept: true,
                clipboard: false,
                external_clipboard: false,
                notification_sync: false,
                discoverable_by_everyone: true,
                identity_bundle: None,
            };
            receive_probe::run_udp_loop(&recv_sock, None, &options, &stop_clone).unwrap()
        });

        // Run the full native sender against the live receiver thread.
        let report = send_files(&SendOptions {
            identity: DidShort::parse("0F1E2D3C").unwrap(),
            name: "Test Sender".to_owned(),
            peer: recv_addr,
            files: vec![photo_path, note_path],
            timeout: Duration::from_secs(15),
            identity_bundle: None,
        })
        .unwrap();

        stop.store(true, Ordering::Relaxed);
        let summary = receiver_handle.join().unwrap();

        assert_eq!(report.files_sent, 2);
        assert_eq!(
            report.total_bytes,
            (photo_bytes.len() + note_bytes.len()) as u64
        );
        assert_eq!(summary.greeted, 1);
        assert_eq!(summary.saved_total, 2);
        assert_eq!(
            std::fs::read(inbox_dir.join("holiday.jpg")).unwrap(),
            photo_bytes
        );
        assert_eq!(
            std::fs::read(inbox_dir.join("note.txt")).unwrap(),
            note_bytes
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn native_bidirectional_clipboard_sync_over_real_sockets() {
        use mc_clipboard::pasteboard::MemoryPasteboard;

        #[derive(Clone)]
        struct SharedPb(Arc<MemoryPasteboard>);
        impl Pasteboard for SharedPb {
            fn read_text(&self) -> io::Result<Option<String>> {
                self.0.read_text()
            }
            fn write_text(&self, text: &str) -> io::Result<()> {
                self.0.write_text(text)
            }
            fn is_sensitive(&self) -> bool {
                self.0.is_sensitive()
            }
        }

        let server_pb = Arc::new(MemoryPasteboard::new());
        let client_pb = Arc::new(MemoryPasteboard::new());

        let recv_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        recv_sock
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let recv_addr = recv_sock.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_server = Arc::clone(&stop);
        let stop_client = Arc::clone(&stop);
        let mut server_bridge =
            ClipboardBridge::new("AABBCCDD", SharedPb(Arc::clone(&server_pb))).unwrap();
        let client_bridge =
            ClipboardBridge::new("0F1E2D3C", SharedPb(Arc::clone(&client_pb))).unwrap();

        let server_handle = std::thread::spawn(move || {
            let options = ReceiveOptions {
                template: None,
                identity: DidShort::parse("AABBCCDD").unwrap(),
                name: "Server Mac",
                phone: None,
                port: 0,
                duration: Some(Duration::from_secs(10)),
                offer_mode: OfferMode::ReceiveFiles,
                inbox_dir: std::env::temp_dir(),
                auto_accept: true,
                clipboard: true,
                external_clipboard: false,
                notification_sync: false,
                discoverable_by_everyone: true,
                identity_bundle: None,
            };
            receive_probe::run_udp_loop_with_clipboard(
                &recv_sock,
                None,
                &options,
                Some(&mut server_bridge),
                &stop_server,
            )
            .unwrap();
        });

        let client_handle = std::thread::spawn(move || {
            sync_clipboard_with_bridge(
                &ClipboardSyncOptions {
                    identity: DidShort::parse("0F1E2D3C").unwrap(),
                    name: "Client Peer".to_owned(),
                    peer: recv_addr,
                    duration: Some(Duration::from_secs(10)),
                    timeout: Duration::from_secs(5),
                    identity_bundle: None,
                },
                client_bridge,
                &stop_client,
            )
            .unwrap();
        });

        // 1. Copy on client -> must arrive on server.
        client_pb.set(Some("hello from phone clipboard"), false);
        let mut synced_to_server = false;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            if server_pb.read_text().unwrap().as_deref() == Some("hello from phone clipboard") {
                synced_to_server = true;
                break;
            }
        }
        assert!(
            synced_to_server,
            "client -> server clipboard sync timed out"
        );

        // 2. Copy on server -> must arrive on client.
        server_pb.set(Some("来自 Mac 的剪贴板内容"), false);
        let mut synced_to_client = false;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            if client_pb.read_text().unwrap().as_deref() == Some("来自 Mac 的剪贴板内容") {
                synced_to_client = true;
                break;
            }
        }
        assert!(
            synced_to_client,
            "server -> client clipboard sync timed out"
        );

        // 3. Copy a concealed password on server -> must NOT propagate to client.
        server_pb.set(Some("super-secret-password"), true);
        std::thread::sleep(Duration::from_millis(450));
        assert_eq!(
            client_pb.read_text().unwrap().as_deref(),
            Some("来自 Mac 的剪贴板内容")
        );

        stop.store(true, Ordering::Relaxed);
        client_handle.join().unwrap();
        server_handle.join().unwrap();
    }

    #[test]
    fn native_send_files_same_account_over_real_sockets() {
        use mc_identity::account::uid_hash_hex;
        use mc_identity::cloud_cert::{build_ecdsa_p256_csr_der, cert3_subject_cn, der_to_pem};
        use mc_proto::did::DidLong;
        use std::fmt::Write as _;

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
                uni_did: "test-unidid".to_owned(),
                device_type: 14,
                private_key_hex,
                cert2_pem: cert_pem.clone(),
                cert3_pem: cert_pem,
                enrolled_at_unix: 1_700_000_000,
            }
        }

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("mcl-same-acct-loopback-{unique}"));
        let src_dir = root.join("src");
        let inbox_dir = root.join("inbox");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&inbox_dir).unwrap();

        let payload = b"same-account verified payload\n".repeat(128);
        let file_path = src_dir.join("same-account.txt");
        std::fs::write(&file_path, &payload).unwrap();

        let server_bundle = test_bundle("1000000001", "Gis8TVpr");
        let client_bundle = test_bundle("1000000001", "Dx4tPFpr");
        let server_did = server_bundle.parsed_did_short().unwrap();
        let client_did = client_bundle.parsed_did_short().unwrap();

        let recv_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        recv_sock
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let recv_addr = recv_sock.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let inbox_clone = inbox_dir.clone();

        let receiver_handle = std::thread::spawn(move || {
            let options = ReceiveOptions {
                template: None,
                identity: server_did,
                name: "SameAccount Receiver",
                phone: None,
                port: 0,
                duration: Some(Duration::from_secs(15)),
                offer_mode: OfferMode::ReceiveFiles,
                inbox_dir: inbox_clone,
                auto_accept: true,
                clipboard: false,
                external_clipboard: false,
                notification_sync: false,
                discoverable_by_everyone: false,
                identity_bundle: Some(server_bundle),
            };
            receive_probe::run_udp_loop(&recv_sock, None, &options, &stop_clone).unwrap()
        });

        let report = send_files(&SendOptions {
            identity: client_did,
            name: "SameAccount Sender".to_owned(),
            peer: recv_addr,
            files: vec![file_path],
            timeout: Duration::from_secs(15),
            identity_bundle: Some(client_bundle),
        })
        .unwrap();

        stop.store(true, Ordering::Relaxed);
        let summary = receiver_handle.join().unwrap();

        assert_eq!(report.files_sent, 1);
        assert_eq!(report.total_bytes, payload.len() as u64);
        assert_eq!(summary.saved_total, 1);
        assert_eq!(
            std::fs::read(inbox_dir.join("same-account.txt")).unwrap(),
            payload
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn native_same_account_mesh_clipboard_sync_over_real_sockets() {
        use mc_identity::account::uid_hash_hex;
        use mc_identity::cloud_cert::{build_ecdsa_p256_csr_der, cert3_subject_cn, der_to_pem};
        use mc_proto::did::DidLong;
        use std::fmt::Write as _;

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
                uni_did: "mesh-test-unidid".to_owned(),
                device_type: 14,
                private_key_hex,
                cert2_pem: cert_pem.clone(),
                cert3_pem: cert_pem,
                enrolled_at_unix: 1_700_000_000,
            }
        }

        use mc_clipboard::pasteboard::MemoryPasteboard;

        #[derive(Clone)]
        struct SharedPb(Arc<MemoryPasteboard>);
        impl Pasteboard for SharedPb {
            fn read_text(&self) -> io::Result<Option<String>> {
                self.0.read_text()
            }
            fn write_text(&self, text: &str) -> io::Result<()> {
                self.0.write_text(text)
            }
            fn is_sensitive(&self) -> bool {
                self.0.is_sensitive()
            }
        }

        let server_bundle = test_bundle("1000000001", "Gis8TVpr");
        let client_bundle = test_bundle("1000000001", "Dx4tPFpr");
        let server_did = server_bundle.parsed_did_short().unwrap();
        let client_did = client_bundle.parsed_did_short().unwrap();

        let server_pb = Arc::new(MemoryPasteboard::new());
        let client_pb = Arc::new(MemoryPasteboard::new());
        let recv_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        recv_sock
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let recv_addr = recv_sock.local_addr().unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_server = Arc::clone(&stop);
        let server_pb_clone = Arc::clone(&server_pb);
        let server_handle = std::thread::spawn(move || {
            let mut bridge =
                ClipboardBridge::new(server_did.to_text(), SharedPb(server_pb_clone)).unwrap();
            let options = ReceiveOptions {
                template: None,
                identity: server_did,
                name: "Mesh Receiver",
                phone: None,
                port: 0,
                duration: Some(Duration::from_secs(15)),
                offer_mode: OfferMode::ReceiveFiles,
                inbox_dir: std::env::temp_dir(),
                auto_accept: true,
                clipboard: true,
                external_clipboard: false,
                notification_sync: false,
                discoverable_by_everyone: false,
                identity_bundle: Some(server_bundle),
            };
            receive_probe::run_udp_loop_with_clipboard(
                &recv_sock,
                None,
                &options,
                Some(&mut bridge),
                &stop_server,
            )
            .unwrap();
        });

        let stop_client = Arc::clone(&stop);
        let client_pb_clone = Arc::clone(&client_pb);
        let client_handle = std::thread::spawn(move || {
            let bridge =
                ClipboardBridge::new(client_did.to_text(), SharedPb(client_pb_clone)).unwrap();
            sync_clipboard_with_bridge(
                &ClipboardSyncOptions {
                    identity: client_did,
                    name: "Mesh Initiator".to_owned(),
                    peer: recv_addr,
                    duration: Some(Duration::from_secs(15)),
                    timeout: Duration::from_secs(10),
                    identity_bundle: Some(client_bundle),
                },
                bridge,
                &stop_client,
            )
            .unwrap();
        });

        // 1. Client -> Server over 00150323 MessageCenter.
        std::thread::sleep(Duration::from_millis(400));
        client_pb.set(Some("mesh-from-initiator"), false);
        let mut to_server = false;
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(50));
            if server_pb.read_text().unwrap().as_deref() == Some("mesh-from-initiator") {
                to_server = true;
                break;
            }
        }
        assert!(
            to_server,
            "initiator -> responder 00150323 clipboard sync timed out"
        );

        // 2. Server -> Client over 00150323 MessageCenter.
        server_pb.set(Some("来自 00150323 Mesh 的中文剪贴板"), false);
        let mut to_client = false;
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(50));
            if client_pb.read_text().unwrap().as_deref() == Some("来自 00150323 Mesh 的中文剪贴板")
            {
                to_client = true;
                break;
            }
        }
        assert!(
            to_client,
            "responder -> initiator 00150323 clipboard sync timed out"
        );

        stop.store(true, Ordering::Relaxed);
        client_handle.join().unwrap();
        server_handle.join().unwrap();
    }

    #[test]
    fn probe_peer_hello_receives_peer_identity_over_udp() {
        let recv_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        recv_sock
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let recv_addr = recv_sock.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);

        let receiver_handle = std::thread::spawn(move || {
            let options = ReceiveOptions {
                template: None,
                identity: DidShort::parse("9160C327").unwrap(),
                name: "Xiaomi 16",
                phone: None,
                port: 0,
                duration: Some(Duration::from_secs(5)),
                offer_mode: OfferMode::Observe,
                inbox_dir: std::env::temp_dir(),
                auto_accept: false,
                clipboard: false,
                external_clipboard: false,
                notification_sync: false,
                discoverable_by_everyone: true,
                identity_bundle: None,
            };
            receive_probe::run_udp_loop(&recv_sock, None, &options, &stop_clone).unwrap()
        });

        let peer = probe_peer_hello(
            DidShort::parse("0F1E2D3C").unwrap(),
            "Test Computer",
            recv_addr,
            None,
            Duration::from_secs(3),
        )
        .expect("probe hello succeeds");

        stop.store(true, Ordering::Relaxed);
        let _ = receiver_handle.join().unwrap();

        assert_eq!(peer.did, "9160C327");
        assert_eq!(peer.name, "Xiaomi 16");
        assert_eq!(peer.ip, "127.0.0.1");
        assert_eq!(peer.port, recv_addr.port());
    }

    #[test]
    fn encode_service_info_matches_hyperos_field_order() {
        let encoded = encode_service_info("com.milink.service", "universalClipboard");
        let fields = mc_proto::pb::decode(&encoded).unwrap();
        assert_eq!(
            mc_proto::pb::text(&fields, 1).as_deref(),
            Some("universalClipboard")
        );
        assert_eq!(
            mc_proto::pb::text(&fields, 2).as_deref(),
            Some("com.milink.service")
        );
        assert_eq!(mc_proto::pb::varint(&fields, 4), Some(1));
    }

    fn test_identity_bundle() -> IdentityCertBundle {
        IdentityCertBundle {
            user_id: "100001".to_owned(),
            uid_hash_hex: "A1B2".to_owned(),
            did_long: "AAAAAAAA".to_owned(),
            did_short: "0F1E2D3C".to_owned(),
            uni_did: "test-unidid".to_owned(),
            device_type: u32::from(mc_proto::platform::default_lyra_device_type()),
            private_key_hex: "00".to_owned(),
            cert2_pem: String::new(),
            cert3_pem: String::new(),
            enrolled_at_unix: 0,
        }
    }

    #[test]
    fn trusted_device_info_reports_platform_model_os_and_caller_name() {
        let bundle = test_identity_bundle();
        let bytes = encode_trusted_device_info("MiConnectLite-Windows", &bundle, false);
        let fields = mc_proto::pb::decode(&bytes).expect("decode device info");
        assert_eq!(
            mc_proto::pb::text(&fields, 1).as_deref(),
            Some("MiConnectLite-Windows")
        );
        assert_eq!(
            mc_proto::pb::text(&fields, 37).as_deref(),
            Some("MiConnectLite-Windows")
        );
        let model_20 = mc_proto::pb::text(&fields, 20).unwrap_or_default();
        let model_24 = mc_proto::pb::text(&fields, 24).unwrap_or_default();
        let os = mc_proto::pb::text(&fields, 34).unwrap_or_default();
        assert_eq!(model_20, model_24);
        assert_eq!(
            mc_proto::pb::varint(&fields, 2),
            Some(u64::from(bundle.device_type))
        );
        if cfg!(windows) {
            assert_eq!(
                mc_proto::pb::varint(&fields, 2),
                Some(u64::from(mc_proto::discovery::TYPE_OTHER_PC)),
                "Windows defaults to OtherPc (21) for LAN-only MiShare"
            );
            assert_eq!(model_20, "Windows PC");
            assert_eq!(os, "Windows");
            for field in [1, 20, 24, 34, 37] {
                let text = mc_proto::pb::text(&fields, field).unwrap_or_default();
                assert!(
                    !text.contains("MacBook"),
                    "field {field} leaked MacBook: {text}"
                );
                assert!(
                    !text.contains("macOS"),
                    "field {field} leaked macOS: {text}"
                );
            }
            let frame = build_mesh_sync_frame_with_options("MiConnectLite-Windows", &bundle, false);
            let frame_text = String::from_utf8_lossy(&frame);
            assert!(!frame_text.contains("MacBook"));
            assert!(!frame_text.contains("macOS"));
        } else if cfg!(target_os = "macos") {
            assert_eq!(model_20, "MacBook");
            assert_eq!(os, "macOS");
        }
    }

    #[test]
    fn trusted_device_info_uses_pad_only_for_notification_sync() {
        let bundle = test_identity_bundle();
        let device = encode_trusted_device_info("Test Computer", &bundle, false);
        let fields = mc_proto::pb::decode(&device).expect("decode device info");
        assert_eq!(
            mc_proto::pb::varint(&fields, 2),
            Some(u64::from(mc_proto::platform::lyra_device_type()))
        );

        let pad_device = encode_trusted_device_info("Test Computer", &bundle, true);
        let pad_fields = mc_proto::pb::decode(&pad_device).expect("decode pad device info");
        assert_eq!(
            mc_proto::pb::varint(&pad_fields, 2),
            Some(u64::from(mc_proto::discovery::TYPE_PAD))
        );

        // The one-shot stale-type cleanup still targets the unified computer
        // identity; notification frames remain TYPE_PAD on top of that.
        let offline = build_mesh_offline_notify_frame("Test Computer", &bundle);
        let outer = mc_proto::pb::decode(&offline[1..]).expect("decode change notify");
        assert_eq!(mc_proto::pb::varint(&outer, 1), Some(3));
        let notify =
            mc_proto::pb::decode(mc_proto::pb::bytes(&outer, 7).expect("ChangeNotifyFrame field"))
                .expect("decode notify");
        assert_eq!(mc_proto::pb::varint(&notify, 1), Some(7));
        let offline_device =
            mc_proto::pb::decode(mc_proto::pb::bytes(&notify, 4).expect("offline device info"))
                .expect("decode offline device");
        assert_eq!(
            mc_proto::pb::varint(&offline_device, 2),
            Some(u64::from(mc_proto::platform::lyra_device_type()))
        );
        assert!(device_type_reset_needed());

        // Verify universalClipboard advertises capability bit [1] and core PC
        // services (publicMetadataVersion, miLyraShareTransfer, cameraP2P) match HyperClix.
        let services: Vec<(String, String, Option<Vec<u8>>)> = fields
            .iter()
            .filter(|f| f.number == 14)
            .filter_map(|f| match &f.value {
                mc_proto::pb::Field::Bytes(raw) => {
                    let svc = mc_proto::pb::decode(raw).ok()?;
                    Some((
                        mc_proto::pb::text(&svc, 2)?,
                        mc_proto::pb::text(&svc, 1)?,
                        mc_proto::pb::bytes(&svc, 3).map(<[u8]>::to_vec),
                    ))
                }
                mc_proto::pb::Field::Varint(_) | mc_proto::pb::Field::Text(_) => None,
            })
            .collect();
        for app in ["com.milink.service", "pcmanager"] {
            assert!(
                services.iter().any(|(a, n, d)| {
                    a == app && n == "universalClipboard" && d.as_deref() == Some(&[1][..])
                }),
                "missing universalClipboard capability bit for {app}"
            );
        }
        assert!(services.iter().any(|(a, n, d)| {
            a == "com.milink.service"
                && n == "publicMetadataVersion"
                && d.as_deref() == Some(&[0, 0][..])
        }));
        assert!(
            services
                .iter()
                .any(|(a, n, _)| a == "pcmanager" && n == "miLyraShareTransfer")
        );
        assert!(
            services
                .iter()
                .any(|(a, n, _)| a == "com.milink.service" && n == "cameraP2P")
        );
    }

    #[test]
    fn stopped_camera_negotiation_returns_without_waiting_for_a_peer() {
        let stop = AtomicBool::new(true);
        let started = Instant::now();
        let result = negotiate_service_channel(
            DidShort::parse("0F1E2D3C").unwrap(),
            "Test Computer",
            "127.0.0.1:9".parse().unwrap(),
            "com.milink.service:cameraCommand",
            None,
            started + Duration::from_secs(8),
            Some(&stop),
            false,
        );
        let Err(error) = result else {
            panic!("a pre-cancelled handshake must not succeed");
        };

        assert!(
            error.is::<OperationCancelled>(),
            "unexpected error: {error}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "cancelled handshake must not wait for its deadline"
        );
    }

    #[test]
    fn trusted_device_info_blank_name_falls_back_on_windows() {
        let bundle = test_identity_bundle();
        let bytes = encode_trusted_device_info("", &bundle, false);
        let fields = mc_proto::pb::decode(&bytes).expect("decode device info");
        let name = mc_proto::pb::text(&fields, 1).unwrap_or_default();
        let alias = mc_proto::pb::text(&fields, 37).unwrap_or_default();
        assert_eq!(name, alias);
        if cfg!(windows) {
            let expected = crate::platform::effective_device_name("");
            assert_eq!(name, expected);
            assert_ne!(name, "");
        } else {
            assert_eq!(name, "");
        }
    }

    #[test]
    fn peer_cache_round_trips_and_deduplicates() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("peers.json");
        assert_eq!(load_cached_peers(&cache_path), Vec::new());

        let stale = DiscoveredPeer {
            did: "9160C327".to_owned(),
            name: "Xiaomi 16".to_owned(),
            ip: "192.168.1.2".to_owned(),
            port: 35863,
            uid_hash_hex: "AF5F".to_owned(),
            same_account: true,
            device_type: None,
            source: PeerSource::Discovery,
        };
        let other = DiscoveredPeer {
            did: "11223344".to_owned(),
            name: "Xiaomi Pad".to_owned(),
            ip: "192.168.1.8".to_owned(),
            port: 40000,
            uid_hash_hex: "0000".to_owned(),
            same_account: false,
            device_type: None,
            source: PeerSource::Discovery,
        };
        save_cached_peers(&cache_path, &[stale, other.clone()]).unwrap();

        let fresh = DiscoveredPeer {
            did: "9160c327".to_owned(),
            name: "Xiaomi 16".to_owned(),
            ip: "192.168.1.2".to_owned(),
            port: 38911,
            uid_hash_hex: "AF5F".to_owned(),
            same_account: true,
            device_type: None,
            source: PeerSource::Discovery,
        };
        save_cached_peers(&cache_path, std::slice::from_ref(&fresh)).unwrap();

        let loaded = load_cached_peers(&cache_path);
        assert_eq!(loaded, vec![fresh, other]);

        std::fs::write(&cache_path, b"not json").unwrap();
        assert_eq!(load_cached_peers(&cache_path), Vec::new());
    }

    #[test]
    fn expand_send_paths_recurses_directories_and_skips_os_junk() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("album");
        let nested = folder.join("sub");
        let hidden_dir = folder.join(".git");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&hidden_dir).unwrap();

        let top_file = root.path().join("note.txt");
        let f1 = folder.join("a.jpg");
        let f2 = nested.join("b.png");
        let ds_store = folder.join(".DS_Store");
        let thumbs = nested.join("Thumbs.db");
        let desktop_ini = nested.join("desktop.ini");
        let hidden_file = hidden_dir.join("HEAD");

        for p in [
            &top_file,
            &f1,
            &f2,
            &ds_store,
            &thumbs,
            &desktop_ini,
            &hidden_file,
        ] {
            std::fs::write(p, b"data").unwrap();
        }

        let expanded = expand_send_paths(&[top_file.clone(), folder, top_file.clone()]);
        assert_eq!(expanded, vec![top_file, f1, f2]);
    }

    #[test]
    fn outbound_file_streams_carry_their_document_mime_and_unique_id() {
        let info = FileInfo {
            name: "年度总结.pdf".to_owned(),
            size: 1_024,
            id: "file_id_3".to_owned(),
            hash: String::new(),
            mime_type: "application/pdf".to_owned(),
        };
        let stream = file_stream_send(4, &info);

        assert_eq!(stream.stream_id, 4);
        assert_eq!(stream.filename, "年度总结.pdf");
        assert_eq!(stream.content_length, 1_024);
        assert_eq!(stream.mime_type, "application/pdf");
        assert_eq!(stream.extra, "file_id_3");
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            guess_mime(&dir.path().join("会议纪要.docx")),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
        );
        assert_eq!(
            guess_mime(&dir.path().join("报价单.xlsx")),
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
        );
    }

    #[test]
    fn primary_nonblocking_keepalive_pump_acks_and_replies_during_long_transfers() {
        let peer_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        peer_sock
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let peer_addr = peer_sock.local_addr().unwrap();

        let started = Instant::now();
        let mut primary = PrimaryClient::open(peer_addr, started).unwrap();
        primary.socket.set_nonblocking(true).unwrap();
        let client_addr =
            SocketAddr::from(([127, 0, 0, 1], primary.socket.local_addr().unwrap().port()));

        let mut peer_ep = Endpoint::new();
        let ping = Endpoint::keepalive_envelope(&Endpoint::build_ping(7));
        for dgram in peer_ep.send_datagrams(&ping, 100).unwrap() {
            peer_sock.send_to(&dgram, client_addr).unwrap();
        }

        let mut buf = [0_u8; 4096];
        let mut saw_pong = false;
        for _ in 0..10 {
            primary.pump_keepalive_nonblocking().unwrap();
            while let Ok((len, from)) = peer_sock.recv_from(&mut buf) {
                assert_eq!(from, client_addr);
                for msg in peer_ep.receive(&buf[..len], 120).unwrap() {
                    if msg.keepalive_body().is_some() {
                        saw_pong = true;
                    }
                }
            }
            if saw_pong {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            saw_pong,
            "primary keepalive pump must answer peer ping with Pong while streaming TCP"
        );
        // Peer KCP must have received ACK so flush never returns SessionError::Unreachable.
        assert!(peer_ep.flush_datagrams(30_000).is_ok());
    }
}
