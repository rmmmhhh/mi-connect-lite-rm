//! Same-account distributed camera control and live WFD RTSP video streaming,
//! independent of the screen mirror.
use crate::native_send::{ChannelClient, OperationCancelled, negotiate_service_channel};
use crate::receive_probe::MirrorPrimaryBridge;
use mc_core::camera::{CameraLayoutState, CameraOrientationMode, CameraPresentation};
use mc_identity::cloud_cert::IdentityCertBundle;
use mc_mirror::ts_demux::{VideoAccessUnit, VideoCodec};
use mc_mirror::wfd_rtsp::{WfdConfig, WfdEvent, run_wfd_client};
use mc_proto::pb::{self, Encoder};
use mc_proto::{channel::ChannelPayload, did::DidShort};
use mc_transport::{endpoint::EndpointError, session::SessionError};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const QUERY: u64 = 3;
const ASSOCIATE: u64 = 5;
const REASSOCIATE: u64 = 11;
const RELEASE: u64 = 7;
const SUCCESS: u64 = 4;
const CAMERA_TYPE: u64 = 2;
const CATEGORY: &str = "CATEG:com.xiaomi.dist.hardware.service:hardware_service:cmd";

static CAMERA_SESSION_LOCK: Mutex<()> = Mutex::new(());

fn hardware_query_retry_delay(retries: u32) -> Duration {
    // The camera SDK may still be enumerating hardware when the first query
    // arrives. Retry quickly at first, then converge on the reference
    // implementation's 1.5s cadence instead of idling for 1.5s after every
    // dropped invitation.
    match retries {
        0 => Duration::from_millis(300),
        1 => Duration::from_millis(600),
        2 => Duration::from_millis(1000),
        _ => Duration::from_millis(1500),
    }
}

fn hardware_packet(
    did: DidShort,
    device_type: u64,
    action: u64,
    info: Option<&[u8]>,
    seq: u32,
) -> Vec<u8> {
    let mut request = Encoder::new();
    request.varint(1, 1_000_030_001).varint(2, action);
    if matches!(action, ASSOCIATE | REASSOCIATE) {
        request.varint(3, 1);
    }
    let effective_type = if device_type == 0 {
        u64::from(mc_proto::platform::lyra_device_type())
    } else {
        device_type
    };
    request.varint(4, effective_type).text(5, "HardwareService");
    if let Some(info) = info {
        request.varint(6, 1).bytes(7, info);
    }
    let mut packet = Encoder::new();
    packet
        .varint(1, 1)
        .text(2, &did.to_text())
        .varint(3, crate::now_millis())
        .text(4, CATEGORY);
    if action == QUERY {
        packet.varint(5, u64::from(seq)).varint(6, 1);
    }
    packet.bytes(8, request.as_slice());
    packet.into_vec()
}

#[derive(Debug, PartialEq)]
enum HardwareReply {
    Camera(Vec<u8>),
    Unconfirmed,
    Completed,
}

fn hardware_reply(data: &[u8], action: u64, _seq: u32) -> Result<Option<HardwareReply>> {
    let fields = pb::decode(data)?;
    if pb::text(&fields, 4).as_deref() != Some(CATEGORY) {
        return Ok(None);
    }
    if action == QUERY {
        // Reference implementations match the reply by category + body
        // action + response code only. packet_type and the optional top-level
        // seq echo are not present on every HyperOS version; requiring them
        // made a valid Xiaomi 13 reply look like a timeout.
        if let Some(code) = pb::varint(&fields, 7)
            && code != 1
        {
            return Err(format!("手机拒绝硬件查询（状态 {code}）").into());
        }
    }
    let Some(body) = pb::bytes(&fields, 8).filter(|b| !b.is_empty()) else {
        return Ok(None);
    };
    let inner = pb::decode(body)?;
    if pb::varint(&inner, 2) != Some(action + 1) {
        return Ok(None);
    }
    if action != QUERY {
        let result = pb::varint(&inner, 8).unwrap_or_default();
        let accepted = match action + 1 {
            6 => matches!(result, 4 | 5),
            8 => matches!(result, 4 | 6),
            _ => result == SUCCESS,
        };
        if !accepted {
            return Err(format!("手机未完成硬件操作 {action}（状态 {result}）").into());
        }
        return Ok(Some(HardwareReply::Completed));
    }
    for field in inner.iter().filter(|f| f.number == 7) {
        if let pb::Field::Bytes(bytes) = &field.value
            && pb::varint(&pb::decode(bytes)?, 4) == Some(CAMERA_TYPE)
        {
            return Ok(Some(HardwareReply::Camera(bytes.clone())));
        }
    }
    Err("手机未提供相机硬件".into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LensSpec {
    camera_id: u32,
    facing: String,
    orientation: u32,
    sizes: Vec<(u32, u32)>,
    max_fps: Option<u64>,
}

impl LensSpec {
    fn preferred_stream_size(&self) -> (u32, u32) {
        if self.sizes.contains(&(1920, 1080)) {
            return (1920, 1080);
        }
        if self.sizes.contains(&(1280, 720)) {
            return (1280, 720);
        }
        self.sizes
            .iter()
            .copied()
            .filter(|&(w, h)| w <= 1920 && h <= 1080)
            .max_by_key(|&(w, h)| u64::from(w) * u64::from(h))
            .or_else(|| self.sizes.first().copied())
            .unwrap_or((1920, 1080))
    }

    fn to_json(&self) -> Value {
        let sizes: Vec<String> = self.sizes.iter().map(|(w, h)| format!("{w}×{h}")).collect();
        json!({
            "cameraId": self.camera_id,
            "facing": self.facing,
            "sizes": sizes,
            "maxFps": self.max_fps,
        })
    }
}

fn parse_lens_specs(info: &[u8]) -> Result<Vec<LensSpec>> {
    let obj = pb::decode(info)?;
    let attrs: Value = serde_json::from_slice(pb::bytes(&obj, 6).ok_or("手机未返回相机参数")?)?;
    let cameras = attrs["attr"].as_array().ok_or("手机未返回镜头列表")?;
    let mut lenses = Vec::new();
    for c in cameras {
        let (Some(id), Some(facing)) = (c["cameraId"].as_u64(), c["facing"].as_str()) else {
            continue;
        };
        let Ok(camera_id) = u32::try_from(id) else {
            continue;
        };
        let default_orientation = if facing == "front" { 270 } else { 90 };
        let orientation = c["orientation"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(default_orientation);
        let preview = &c["character"]["preview"];
        let sizes: Vec<(u32, u32)> = preview["sizes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|size| {
                let w = u32::try_from(size["width"].as_u64()?).ok()?;
                let h = u32::try_from(size["height"].as_u64()?).ok()?;
                (w > 0 && h > 0).then_some((w, h))
            })
            .collect();
        let max_fps = preview["fps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|range| range["upper"].as_u64())
            .max();
        lenses.push(LensSpec {
            camera_id,
            facing: facing.to_owned(),
            orientation,
            sizes,
            max_fps,
        });
    }
    if lenses.is_empty() {
        return Err("未发现可用镜头".into());
    }
    Ok(lenses)
}

fn lens_list(info: &[u8]) -> Result<Vec<Value>> {
    Ok(parse_lens_specs(info)?
        .into_iter()
        .map(|spec| spec.to_json())
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StreamEndpoint {
    addr: SocketAddr,
    width: u32,
    height: u32,
}

fn parse_configure_endpoint(
    config: &Value,
    fallback_ip: IpAddr,
    fallback_size: (u32, u32),
) -> Result<StreamEndpoint> {
    let port = u16::try_from(
        config["port"]
            .as_u64()
            .filter(|&p| p > 0)
            .ok_or("手机未返回相机流端口")?,
    )?;
    let ip = config["ip"]
        .as_str()
        .and_then(|s| s.parse::<IpAddr>().ok())
        .unwrap_or(fallback_ip);
    let stream = config["outputStreams"].as_array().and_then(|a| a.first());
    let width = stream
        .and_then(|s| s["width"].as_u64())
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
        .unwrap_or(fallback_size.0);
    let height = stream
        .and_then(|s| s["height"].as_u64())
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
        .unwrap_or(fallback_size.1);
    Ok(StreamEndpoint {
        addr: SocketAddr::new(ip, port),
        width,
        height,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CameraCallback {
    Orientation(i64),
    Disconnected(String),
}

fn parse_camera_callback(msg: &Value) -> Option<CameraCallback> {
    let method = msg["method"].as_str()?;
    let event = method.rsplit('.').next().unwrap_or(method);
    match event {
        "onCustomCallback" => {
            let params = msg["params"].as_array()?;
            if params.first()?.as_str()? == "deviceOrientation" {
                let degrees = params.get(1)?.as_i64()?;
                return Some(CameraCallback::Orientation(degrees));
            }
            None
        }
        "onDisconnected" => Some(CameraCallback::Disconnected("手机已断开跨设备相机".into())),
        "onError" => {
            let code = msg["params"]
                .as_array()
                .and_then(|p| p.first())
                .and_then(Value::as_i64)
                .map_or_else(|| "未知错误".to_owned(), |c| c.to_string());
            Some(CameraCallback::Disconnected(format!(
                "手机相机发生错误（{code}）"
            )))
        }
        _ => None,
    }
}

struct Camera {
    inbox: VecDeque<Vec<u8>>,
    notifications: VecDeque<Value>,
    remote: String,
    bundle: IdentityCertBundle,
    primary: MirrorPrimaryBridge,
    channel: ChannelClient,
    tx: u64,
    local_seq: u64,
    id: u32,
    lens: Option<u32>,
    /// Shared window stop flag. `None` for one-shot capability/probe sessions.
    stop: Option<Arc<AtomicBool>>,
}

#[derive(Debug, thiserror::Error)]
#[error("相机服务未确认硬件关联（-20006）。")]
struct NoAssociation;

fn check_camera_result(method: &str, result: &Value) -> Result<()> {
    match result["code"].as_i64() {
        Some(0) => Ok(()),
        Some(-20006) if method == "open" => Err(NoAssociation.into()),
        Some(code) => Err(format!("手机拒绝相机 {method} 请求（{code}）").into()),
        None => Err(format!("相机 {method} 未返回状态码").into()),
    }
}

impl Camera {
    fn is_cancelled(&self) -> bool {
        self.stop
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Acquire))
    }

    fn ensure_active(&self) -> Result<()> {
        if self.is_cancelled() {
            return Err(Box::new(OperationCancelled));
        }
        Ok(())
    }

    fn connect(
        identity: DidShort,
        name: &str,
        peer: SocketAddr,
        bundle: &IdentityCertBundle,
        service: &str,
        attach_mesh: bool,
        stop: Option<Arc<AtomicBool>>,
    ) -> Result<Self> {
        let started = Instant::now();
        let (primary, channel, hello, tx, shared_mesh) = negotiate_service_channel(
            identity,
            name,
            peer,
            service,
            Some(bundle),
            started + Duration::from_secs(8),
            stop.as_deref(),
            attach_mesh,
        )?;
        if stop
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return Err(Box::new(OperationCancelled));
        }
        if !hello
            .device
            .account_hash
            .eq_ignore_ascii_case(&bundle.uid_hash_hex)
        {
            return Err("仅允许同账号手机".into());
        }
        let mut primary = MirrorPrimaryBridge::from_primary(
            primary,
            &hello,
            name.to_owned(),
            identity,
            bundle.user_id.clone(),
            None,
            false,
        )?;
        primary.restore_shared_mesh(shared_mesh);
        let mut cam = Self {
            inbox: VecDeque::new(),
            notifications: VecDeque::new(),
            remote: hello.device.device_id,
            bundle: bundle.clone(),
            primary,
            channel,
            tx,
            local_seq: if attach_mesh { 2 } else { 1 },
            id: 0,
            lens: None,
            stop,
        };
        cam.channel.set_nonblocking(true)?;
        cam.pump()?;
        Ok(cam)
    }

    fn camera_info(&mut self, did: DidShort) -> Result<Vec<u8>> {
        match self.hardware(did, QUERY, None, None)? {
            HardwareReply::Camera(info) => Ok(info),
            _ => Err("未收到相机硬件参数".into()),
        }
    }

    fn pump(&mut self) -> Result<()> {
        self.ensure_active()?;
        let _ = self.primary.poll(Some(&self.bundle), &|_| {});
        for data in self.primary.drain_hardware_payloads() {
            if self.inbox.len() >= 64 {
                return Err("相机待处理消息过多".into());
            }
            self.inbox.push_back(data);
        }
        for raw in self.channel.poll_raw_batch()? {
            if let Some(
                ChannelPayload::Bytes(data) | ChannelPayload::Message { payload: data, .. },
            ) = self.channel.decode_channel_payload(&raw)?
            {
                if self.inbox.len() >= 64 {
                    return Err("相机待处理消息过多".into());
                }
                self.inbox.push_back(data);
            }
        }
        Ok(())
    }

    fn ack_incoming_rpc_request(&mut self, msg: &Value) {
        if msg.get("method").is_some()
            && let Some(req_id) = msg.get("id").filter(|v| !v.is_null())
        {
            let ack = json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": Value::Null,
            });
            if let Ok(bytes) = serde_json::to_vec(&ack) {
                let _ = self.channel.send_express(&bytes);
            }
        }
    }

    fn drain_notifications(&mut self) -> Vec<Value> {
        while let Some(data) = self.inbox.pop_front() {
            if let Ok(msg) = serde_json::from_slice::<Value>(&data) {
                self.ack_incoming_rpc_request(&msg);
                self.notifications.push_back(msg);
            }
        }
        self.notifications.drain(..).collect()
    }

    fn hardware(
        &mut self,
        did: DidShort,
        action: u64,
        info: Option<&[u8]>,
        mut other: Option<&mut Self>,
    ) -> Result<HardwareReply> {
        if action != RELEASE {
            self.ensure_active()?;
        }
        self.id += 1;
        let request = hardware_packet(
            did,
            u64::from(self.bundle.device_type),
            action,
            info,
            self.id,
        );
        self.channel.send_express(&request)?;
        let mut last_sent = Instant::now();
        let mut query_retries = 0_u32;
        let mut reverse_hw_ready = self.primary.has_ready_hardware_channel();
        let deadline = Instant::now()
            + Duration::from_secs(if action == ASSOCIATE {
                65
            } else if action == QUERY {
                15
            } else {
                2
            });
        while Instant::now() < deadline {
            if self.is_cancelled() || other.as_deref().is_some_and(Camera::is_cancelled) {
                if action == RELEASE {
                    return Ok(HardwareReply::Unconfirmed);
                }
                return Err(Box::new(OperationCancelled));
            }
            if let Some(cam) = other.as_deref_mut() {
                cam.pump()?;
            }
            self.pump()?;
            while let Some(data) = self.inbox.pop_front() {
                if let Some(reply) = hardware_reply(&data, action, self.id)? {
                    return Ok(reply);
                }
            }
            // The phone drops early QUERY packets sent before its reverse
            // `distributedHardware` channel finishes SocketNegotiation. As soon
            // as that reverse channel transitions to ready, resend immediately
            // instead of waiting out the backoff timer.
            let now_ready = self.primary.has_ready_hardware_channel();
            if action == QUERY && !reverse_hw_ready && now_ready {
                reverse_hw_ready = true;
                self.channel.send_express(&request)?;
                last_sent = Instant::now();
                println!(
                    "-> resend hardware query on reverse channel ready (seq {})",
                    self.id
                );
            } else if action == QUERY
                && last_sent.elapsed() >= hardware_query_retry_delay(query_retries)
            {
                self.channel.send_express(&request)?;
                last_sent = Instant::now();
                query_retries = query_retries.saturating_add(1);
                println!("-> resend hardware query (seq {})", self.id);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if self.is_cancelled() && action != RELEASE {
            return Err(Box::new(OperationCancelled));
        }
        if action != QUERY {
            return Ok(HardwareReply::Unconfirmed);
        }
        Err(format!("手机硬件请求超时（操作 {action}）").into())
    }

    fn call(&mut self, method: &str, params: &Value) -> Result<Value> {
        self.call_with_hardware(method, params, None)
    }

    fn call_with_hardware(
        &mut self,
        method: &str,
        params: &Value,
        hardware: Option<&mut Self>,
    ) -> Result<Value> {
        self.send_rpc(method, params)?;
        self.wait_reply(method, hardware)
    }

    fn send_rpc(&mut self, method: &str, params: &Value) -> Result<()> {
        self.id += 1;
        let msg = json!({
            "jsonrpc": "2.0",
            "id": self.id,
            "method": format!("rpcCamera.{method}"),
            "params": params,
        });
        self.channel.send_express(&serde_json::to_vec(&msg)?)?;
        Ok(())
    }

    fn wait_reply(&mut self, method: &str, mut hardware: Option<&mut Self>) -> Result<Value> {
        let limit = match method {
            "open" | "configure" => 30,
            _ => 5,
        };
        let deadline = Instant::now() + Duration::from_secs(limit);
        while Instant::now() < deadline {
            if self.is_cancelled() || hardware.as_deref().is_some_and(Camera::is_cancelled) {
                return Err(Box::new(OperationCancelled));
            }
            if let Some(hw) = hardware.as_deref_mut() {
                hw.pump()?;
            }
            self.pump()?;
            while let Some(data) = self.inbox.pop_front() {
                let reply: Value = serde_json::from_slice(&data)?;
                if reply["id"] == self.id && reply.get("method").is_none() {
                    if let Some(error) = reply.get("error").filter(|v| !v.is_null()) {
                        return Err(format!("camera {method}: {}", error["code"]).into());
                    }
                    let result = &reply["result"];
                    check_camera_result(method, result)?;
                    return Ok(result.clone());
                }
                self.ack_incoming_rpc_request(&reply);
                self.notifications.push_back(reply);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(format!("手机相机 {method} 请求超时").into())
    }

    fn close(&mut self) -> Result<()> {
        if let Some(lens) = self.lens.take() {
            self.call("close", &json!([1, lens]))?;
        }
        Ok(())
    }

    fn open(&mut self, hw: &str, lens: u32, hardware: &mut Self) -> Result<()> {
        let cb = json!({
            "packageName": "com.milink.service",
            "name": "cameraCommand",
            "handleName": format!("CameraCallback@{}", crate::now_millis()),
        });
        self.send_rpc("open", &json!([1, lens, hw, 1, cb]))?;
        // The phone can indicate camera use before the RPC result arrives.
        // Track the close obligation even on timeout or rejection.
        self.lens = Some(lens);
        self.wait_reply("open", Some(hardware))?;
        Ok(())
    }

    fn configure(
        &mut self,
        lens: &LensSpec,
        fallback_ip: IpAddr,
        hardware: &mut Self,
    ) -> Result<StreamEndpoint> {
        let (width, height) = lens.preferred_stream_size();
        let params = json!([
            1,
            lens.camera_id,
            lens.orientation,
            1,
            [{
                "height": height,
                "width": width,
                "type": 1,
                "origin_width": 0,
                "origin_height": 0,
            }]
        ]);
        let reply = self.call_with_hardware("configure", &params, Some(hardware))?;
        parse_configure_endpoint(&reply, fallback_ip, (width, height))
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        let _ = self.close();
        let _ = self.primary.send_graceful_disconnect(
            &self.bundle,
            self.tx,
            self.local_seq,
            self.local_seq,
        );
    }
}

const TS_PACKET_LEN: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;
const MAX_LOCAL_TS_CLIENTS: usize = 4;

struct LocalTsState {
    clients: Vec<TcpStream>,
    pat_packet: Option<[u8; TS_PACKET_LEN]>,
    pmt_pid: Option<u16>,
    pmt_packet: Option<[u8; TS_PACKET_LEN]>,
}

/// Loopback-only HTTP MPEG-2 TS fan-out server (`http://127.0.0.1:<port>/camera.ts`)
/// for OBS Studio Media Source and other local consumers without transcoding.
struct LocalTsBroadcaster {
    url: String,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<LocalTsState>>,
    accept_thread: Option<JoinHandle<()>>,
}

impl LocalTsBroadcaster {
    fn start() -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let url = format!("http://127.0.0.1:{port}/camera.ts");
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(LocalTsState {
            clients: Vec::new(),
            pat_packet: None,
            pmt_pid: None,
            pmt_packet: None,
        }));
        let stop_bg = Arc::clone(&stop);
        let state_bg = Arc::clone(&state);
        let accept_thread = std::thread::Builder::new()
            .name("mcl-camera-ts-http".to_owned())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nodelay(true);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                            let _ = stream.set_write_timeout(Some(Duration::from_millis(80)));
                            let mut req = [0_u8; 1024];
                            let _ = stream.read(&mut req);
                            let header: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
                            // Register the stream *before* replying, and reply through the
                            // registered handle. A consumer that has read the response head
                            // is then guaranteed to receive everything pushed afterwards.
                            // Replying first left a window where a push right after the head
                            // was dropped, which Windows thread scheduling hit deterministically.
                            if let Ok(mut guard) = state_bg.lock() {
                                if let Some(pat) = guard.pat_packet {
                                    let _ = stream.write_all(&pat);
                                }
                                if let Some(pmt) = guard.pmt_packet {
                                    let _ = stream.write_all(&pmt);
                                }
                                if guard.clients.len() >= MAX_LOCAL_TS_CLIENTS {
                                    guard.clients.remove(0);
                                }
                                guard.clients.push(stream);
                                if let Some(registered) = guard.clients.last_mut() {
                                    let _ = registered.write_all(header);
                                }
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => break,
                    }
                }
            })?;
        Ok(Self {
            url,
            stop,
            state,
            accept_thread: Some(accept_thread),
        })
    }

    fn url(&self) -> &str {
        &self.url
    }

    fn push_ts(&self, bytes: &[u8]) {
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        Self::cache_psi_packets(&mut guard, bytes);
        guard
            .clients
            .retain_mut(|client| client.write_all(bytes).is_ok());
    }

    fn cache_psi_packets(state: &mut LocalTsState, bytes: &[u8]) {
        for chunk in bytes.as_chunks::<TS_PACKET_LEN>().0 {
            if chunk[0] != TS_SYNC_BYTE {
                continue;
            }
            let pid = (u16::from(chunk[1] & 0x1f) << 8) | u16::from(chunk[2]);
            let pusi = (chunk[1] & 0x40) != 0;
            if pid == 0x0000 && pusi {
                let mut pkt = [0_u8; TS_PACKET_LEN];
                pkt.copy_from_slice(chunk);
                state.pat_packet = Some(pkt);
                if let Some(pmt_pid) = parse_pat_pmt_pid(chunk) {
                    state.pmt_pid = Some(pmt_pid);
                }
            } else if state.pmt_pid == Some(pid) && pusi {
                let mut pkt = [0_u8; TS_PACKET_LEN];
                pkt.copy_from_slice(chunk);
                state.pmt_packet = Some(pkt);
            }
        }
    }
}

impl Drop for LocalTsBroadcaster {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        if let Ok(mut guard) = self.state.lock() {
            guard.clients.clear();
        }
    }
}

fn parse_pat_pmt_pid(pkt: &[u8]) -> Option<u16> {
    let afc = (pkt[3] >> 4) & 0x03;
    let mut offset = 4_usize;
    if afc == 2 || afc == 3 {
        let adap_len = usize::from(*pkt.get(offset)?);
        offset = offset.checked_add(1 + adap_len)?;
    }
    if afc == 0 || afc == 2 || offset >= pkt.len() {
        return None;
    }
    let payload = &pkt[offset..];
    let pointer = usize::from(*payload.first()?);
    let sec = payload.get(1 + pointer..)?;
    if *sec.first()? != 0x00 || sec.len() < 12 {
        return None;
    }
    let section_len = usize::from(u16::from_be_bytes([sec[1] & 0x0f, sec[2]]));
    let entries_end = (3 + section_len).saturating_sub(4).min(sec.len());
    let mut pos = 8_usize;
    while pos + 4 <= entries_end {
        let program_num = u16::from_be_bytes([sec[pos], sec[pos + 1]]);
        let pid = u16::from_be_bytes([sec[pos + 2] & 0x1f, sec[pos + 3]]);
        if program_num != 0 {
            return Some(pid);
        }
        pos += 4;
    }
    None
}

struct ActiveWfd {
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ActiveWfd {
    fn spawn<F>(
        endpoint: StreamEndpoint,
        ts_sink: Option<Arc<Mutex<Option<LocalTsBroadcaster>>>>,
        mut on_video: F,
    ) -> Self
    where
        F: FnMut(VideoAccessUnit) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let done_bg = Arc::clone(&done);
        let emit_raw_ts = ts_sink.is_some();
        let handle = std::thread::Builder::new()
            .name("mcl-camera-wfd".to_owned())
            .spawn(move || {
                let cfg = WfdConfig {
                    server: endpoint.addr,
                    connect_timeout: Duration::from_secs(5),
                    prefer_tcp_interleaved: true,
                    auth_key: None,
                    preferred_video_size: Some((endpoint.width, endpoint.height)),
                    emit_raw_ts,
                };
                if let Err(err) = run_wfd_client(&cfg, &stop_bg, |ev| match ev {
                    WfdEvent::Video(au) => on_video(au),
                    WfdEvent::TransportStream(bytes) => {
                        if let Some(sink) = &ts_sink
                            && let Ok(guard) = sink.lock()
                            && let Some(broadcaster) = guard.as_ref()
                        {
                            broadcaster.push_ts(&bytes);
                        }
                    }
                    _ => {}
                }) {
                    eprintln!("<- camera WFD stopped with error: {err}");
                }
                done_bg.store(true, Ordering::Release);
            })
            .ok();
        Self { stop, done, handle }
    }

    fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ActiveWfd {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn associate_and_open(
    hw: &mut Camera,
    cam: &mut Camera,
    identity: DidShort,
    info: &[u8],
    hw_id: &str,
    lens_id: u32,
) -> Result<HardwareReply> {
    let t_assoc = Instant::now();
    let mut association = hw.hardware(identity, ASSOCIATE, Some(info), Some(cam))?;
    println!(
        "<- camera ASSOCIATE done after {:.2?} ({association:?})",
        t_assoc.elapsed()
    );
    if association != HardwareReply::Completed {
        return Err("手机未确认相机硬件关联".into());
    }
    let t_open = Instant::now();
    let first = cam.open(hw_id, lens_id, hw);
    println!(
        "<- camera rpcCamera.open #1 done after {:.2?} (ok={})",
        t_open.elapsed(),
        first.is_ok()
    );
    if !first
        .as_ref()
        .is_err_and(|error| error.is::<NoAssociation>())
    {
        first?;
        return Ok(association);
    }
    // UPDATEDEFAULT is only for a stale association, never for permission errors.
    let t_reassoc = Instant::now();
    association = hw.hardware(identity, REASSOCIATE, Some(info), Some(cam))?;
    println!(
        "<- camera REASSOCIATE done after {:.2?} ({association:?})",
        t_reassoc.elapsed()
    );
    if association != HardwareReply::Completed {
        first?;
    }
    let t_open2 = Instant::now();
    cam.open(hw_id, lens_id, hw)?;
    println!(
        "<- camera rpcCamera.open #2 done after {:.2?}",
        t_open2.elapsed()
    );
    Ok(association)
}

fn release_hardware(
    hw: &mut Camera,
    identity: DidShort,
    name: &str,
    peer: SocketAddr,
    bundle: &IdentityCertBundle,
    info: &[u8],
) -> Result<HardwareReply> {
    recover_release(hw.hardware(identity, RELEASE, Some(info), None), || {
        let mut fresh = Camera::connect(
            identity,
            name,
            peer,
            bundle,
            "com.milink.service:distributedHardware",
            false,
            None,
        )?;
        if fresh.remote != hw.remote {
            return Err("设备标识已变化，未发送释放请求".into());
        }
        fresh.hardware(identity, RELEASE, Some(info), None)
    })
}

/// Read the phone's distributed camera capabilities without activating any lens.
pub fn capabilities(options: &crate::native_mirror::MirrorOptions) -> Result<Vec<Value>> {
    let bundle = options
        .identity_bundle
        .as_ref()
        .ok_or("请先登录同一小米账号")?;
    let mut hw = Camera::connect(
        options.identity,
        &options.name,
        options.peer,
        bundle,
        "com.milink.service:distributedHardware",
        false,
        None,
    )?;
    let info = hw.camera_info(options.identity)?;
    lens_list(&info)
}

/// A lens selected by the CLI or by a device-specific camera picker.
#[derive(Debug, Clone, Copy)]
pub enum Lens<'a> {
    /// Automatically choose the front lens when available, otherwise the first lens.
    Auto,
    /// Facing reported by the phone.
    Facing(&'a str),
    /// Numeric camera ID from the latest capability list.
    Id(u32),
}

/// Control commands accepted by a live native camera streaming session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraSessionCommand {
    /// Switch to another advertised numeric camera ID on the same phone.
    SwitchLens(u32),
    /// Enable or disable the local loopback HTTP MPEG-TS bridge (`127.0.0.1`) for OBS Media Source.
    SetLocalStream(bool),
    /// Change framing orientation mode (`auto`, `portrait`, or `landscape`).
    SetOrientationMode(CameraOrientationMode),
    /// Advance manual clockwise rotation by 90 degrees (`0 → 90 → 180 → 270 → 0`).
    RotateClockwise,
    /// Reset manual extra rotation back to 0 degrees.
    ResetRotation,
    /// Stop streaming, close the lens, and release camera hardware.
    Stop,
}

/// Lifecycle and metadata events emitted by [`run_stream`].
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CameraStreamEvent {
    /// Establishing same-account mesh sync, hardware association, and WFD media link.
    Connecting,
    /// Video streaming is active on the selected lens.
    Streaming {
        /// Active numeric camera ID.
        camera_id: u32,
        /// Lens facing (`"front"` or `"back"`).
        facing: String,
        /// Negotiated video stream width in pixels.
        width: u32,
        /// Negotiated video stream height in pixels.
        height: u32,
        /// Full lens list advertised by the phone for in-window lens switching.
        lenses: Vec<Value>,
    },
    /// Local loopback HTTP MPEG-TS bridge was started or stopped.
    LocalStreamChanged {
        /// Loopback URL (`http://127.0.0.1:<port>/camera.ts`) when active, or `None` when disabled.
        url: Option<String>,
    },
    /// Camera orientation or framing presentation changed.
    OrientationChanged {
        /// Latest device orientation degrees reported by `cameraCommand` (`0`/`90`/`180`/`270`).
        degrees: i64,
        /// Computed cross-platform presentation geometry and framing flags.
        presentation: CameraPresentation,
    },
    /// Streaming stopped cleanly (locally or by phone user).
    Stopped {
        /// Human-readable stop reason.
        reason: String,
    },
    /// Session terminated due to an error.
    Error {
        /// Human-readable error message.
        message: String,
    },
}

impl CameraStreamEvent {
    fn from_presentation(presentation: CameraPresentation) -> Self {
        Self::OrientationChanged {
            degrees: i64::from(presentation.device_orientation.unwrap_or(0)),
            presentation,
        }
    }
}

/// Runs a live same-account native phone camera streaming session until `stop`
/// is triggered, [`CameraSessionCommand::Stop`] arrives, or the phone ends the stream.
///
/// Always tears down the WFD RTSP session, closes the active lens, and releases
/// distributed camera hardware before returning.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub fn run_stream<V, E>(
    identity: DidShort,
    name: &str,
    peer: SocketAddr,
    bundle: &IdentityCertBundle,
    initial_lens: Lens<'_>,
    stop: &Arc<AtomicBool>,
    commands: &mpsc::Receiver<CameraSessionCommand>,
    on_video: V,
    mut on_event: E,
) -> Result<()>
where
    V: FnMut(VideoAccessUnit) + Send + 'static,
    E: FnMut(CameraStreamEvent),
{
    // A just-closed window can leave its worker finishing a bounded handshake
    // (association alone may wait up to 65 s). Failing the *new* window with
    // "已有原生相机任务正在运行" made every retry for the next minute fail with
    // no phone activity. Wait for the previous worker to release instead, and
    // drop this session if its own window was closed while it waited.
    // Never block a freshly opened window behind a previous worker that is
    // still finishing an obsolete handshake. If this window is itself closed
    // while waiting, give up immediately; the old worker observes its own stop
    // flag and releases the lock after its bounded cleanup.
    let _guard = loop {
        match CAMERA_SESSION_LOCK.try_lock() {
            Ok(guard) => break guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                break poisoned.into_inner();
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                if stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let startup = Instant::now();
    on_event(CameraStreamEvent::Connecting);

    let mut hw = Camera::connect(
        identity,
        name,
        peer,
        bundle,
        "com.milink.service:distributedHardware",
        true,
        Some(Arc::clone(stop)),
    )?;
    println!("<- camera hw channel ready after {:.2?}", startup.elapsed());
    let info = hw.camera_info(identity)?;
    println!(
        "<- camera hardware metadata ready after {:.2?}",
        startup.elapsed()
    );
    let specs = parse_lens_specs(&info)?;
    let lenses_json: Vec<Value> = specs.iter().map(LensSpec::to_json).collect();
    let hw_id = pb::text(&pb::decode(&info)?, 1)
        .filter(|v| !v.is_empty())
        .ok_or("手机未返回相机硬件标识")?;

    let mut cam = Camera::connect(
        identity,
        name,
        peer,
        bundle,
        "com.milink.service:cameraCommand",
        false,
        Some(Arc::clone(stop)),
    )?;
    let versions = cam.call("querySupportedVersions", &json!([]))?;
    println!(
        "<- camera command channel & versions ready after {:.2?}",
        startup.elapsed()
    );
    if !versions["supportedVersions"]
        .as_array()
        .is_some_and(|v| v.contains(&json!(1)))
    {
        return Err("手机相机协议 v1 不可用".into());
    }
    if hw.remote.is_empty() || hw.remote != cam.remote {
        return Err("相机命令与硬件服务的设备标识不一致".into());
    }

    let mut active_spec = find_lens(&specs, &initial_lens)
        .ok_or("指定的手机镜头不可用")?
        .clone();

    let video_cb = Arc::new(Mutex::new(on_video));
    let ts_sink: Arc<Mutex<Option<LocalTsBroadcaster>>> = Arc::new(Mutex::new(None));
    let mut active_wfd: Option<ActiveWfd> = None;
    let mut stop_reason = "已关闭手机相机".to_owned();

    let session_result = (|| -> Result<()> {
        let _ = associate_and_open(
            &mut hw,
            &mut cam,
            identity,
            &info,
            &hw_id,
            active_spec.camera_id,
        )?;
        let endpoint = cam.configure(&active_spec, peer.ip(), &mut hw)?;
        let mut layout = CameraLayoutState::new(endpoint.width, endpoint.height);
        for msg in cam.drain_notifications() {
            if let Some(CameraCallback::Orientation(degrees)) = parse_camera_callback(&msg) {
                let _ = layout.set_device_orientation(degrees);
            }
        }
        let cb = Arc::clone(&video_cb);
        active_wfd = Some(ActiveWfd::spawn(
            endpoint,
            Some(Arc::clone(&ts_sink)),
            move |au| {
                if let Ok(mut guard) = cb.lock() {
                    guard(au);
                }
            },
        ));
        on_event(CameraStreamEvent::Streaming {
            camera_id: active_spec.camera_id,
            facing: active_spec.facing.clone(),
            width: endpoint.width,
            height: endpoint.height,
            lenses: lenses_json.clone(),
        });
        println!("-> camera stream ready after {:.2?}", startup.elapsed());
        let mut last_presentation = layout.presentation();
        on_event(CameraStreamEvent::from_presentation(last_presentation));

        while !stop.load(Ordering::Acquire) {
            hw.pump()?;
            cam.pump()?;

            let mut phone_disconnected = false;
            for msg in cam.drain_notifications() {
                match parse_camera_callback(&msg) {
                    Some(CameraCallback::Orientation(degrees)) => {
                        if let Some(next) = layout.set_device_orientation(degrees)
                            && next != last_presentation
                        {
                            last_presentation = next;
                            on_event(CameraStreamEvent::from_presentation(next));
                        }
                    }
                    Some(CameraCallback::Disconnected(reason)) => {
                        stop_reason = reason;
                        phone_disconnected = true;
                    }
                    None => {}
                }
            }
            if phone_disconnected {
                break;
            }
            if active_wfd.as_ref().is_some_and(ActiveWfd::is_done) {
                "手机已停止跨设备相机视频流".clone_into(&mut stop_reason);
                break;
            }

            let mut switch_target = None;
            let mut local_stream_toggle = None;
            let mut stop_requested = false;
            let mut layout_changed = false;
            while let Ok(cmd) = commands.try_recv() {
                match cmd {
                    CameraSessionCommand::Stop => stop_requested = true,
                    CameraSessionCommand::SwitchLens(id) => switch_target = Some(id),
                    CameraSessionCommand::SetLocalStream(enable) => {
                        local_stream_toggle = Some(enable);
                    }
                    CameraSessionCommand::SetOrientationMode(mode) => {
                        let next = layout.set_mode(mode);
                        if next != last_presentation {
                            last_presentation = next;
                            layout_changed = true;
                        }
                    }
                    CameraSessionCommand::RotateClockwise => {
                        last_presentation = layout.rotate_clockwise();
                        layout_changed = true;
                    }
                    CameraSessionCommand::ResetRotation => {
                        let next = layout.reset_rotation();
                        if next != last_presentation {
                            last_presentation = next;
                            layout_changed = true;
                        }
                    }
                }
            }
            if stop_requested {
                break;
            }
            if layout_changed {
                on_event(CameraStreamEvent::from_presentation(last_presentation));
            }
            if let Some(enable) = local_stream_toggle
                && let Ok(mut guard) = ts_sink.lock()
            {
                if enable {
                    if let Some(existing) = guard.as_ref() {
                        on_event(CameraStreamEvent::LocalStreamChanged {
                            url: Some(existing.url().to_owned()),
                        });
                    } else {
                        match LocalTsBroadcaster::start() {
                            Ok(broadcaster) => {
                                let url = broadcaster.url().to_owned();
                                *guard = Some(broadcaster);
                                on_event(CameraStreamEvent::LocalStreamChanged { url: Some(url) });
                            }
                            Err(err) => {
                                on_event(CameraStreamEvent::Error {
                                    message: format!("无法启动本地 OBS 流服务：{err}"),
                                });
                            }
                        }
                    }
                } else {
                    *guard = None;
                    on_event(CameraStreamEvent::LocalStreamChanged { url: None });
                }
            }
            if let Some(target_id) = switch_target
                && target_id != active_spec.camera_id
                && let Some(next_spec) = specs.iter().find(|s| s.camera_id == target_id).cloned()
            {
                if let Some(mut wfd) = active_wfd.take() {
                    wfd.stop_and_join();
                }
                cam.close()?;
                cam.open(&hw_id, next_spec.camera_id, &mut hw)?;
                let next_endpoint = cam.configure(&next_spec, peer.ip(), &mut hw)?;
                let _ = layout.set_stream_size(next_endpoint.width, next_endpoint.height);
                for msg in cam.drain_notifications() {
                    if let Some(CameraCallback::Orientation(degrees)) = parse_camera_callback(&msg)
                    {
                        let _ = layout.set_device_orientation(degrees);
                    }
                }
                let cb = Arc::clone(&video_cb);
                active_wfd = Some(ActiveWfd::spawn(
                    next_endpoint,
                    Some(Arc::clone(&ts_sink)),
                    move |au| {
                        if let Ok(mut guard) = cb.lock() {
                            guard(au);
                        }
                    },
                ));
                active_spec = next_spec;
                on_event(CameraStreamEvent::Streaming {
                    camera_id: active_spec.camera_id,
                    facing: active_spec.facing.clone(),
                    width: next_endpoint.width,
                    height: next_endpoint.height,
                    lenses: lenses_json.clone(),
                });
                let next_presentation = layout.presentation();
                if next_presentation != last_presentation {
                    last_presentation = next_presentation;
                    on_event(CameraStreamEvent::from_presentation(next_presentation));
                }
            }

            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    })();

    if let Some(mut wfd) = active_wfd.take() {
        wfd.stop_and_join();
    }
    if let Ok(mut guard) = ts_sink.lock() {
        *guard = None;
    }
    let closed = cam.close();
    drop(cam);
    let released = release_hardware(&mut hw, identity, name, peer, bundle, &info);
    let _ = (closed, released);

    match session_result {
        Ok(()) => {
            on_event(CameraStreamEvent::Stopped {
                reason: stop_reason,
            });
            Ok(())
        }
        Err(err) => {
            on_event(CameraStreamEvent::Error {
                message: err.to_string(),
            });
            Err(err)
        }
    }
}

fn find_lens<'a>(specs: &'a [LensSpec], selected: &Lens<'_>) -> Option<&'a LensSpec> {
    match selected {
        Lens::Auto => specs
            .iter()
            .find(|c| c.facing == "front")
            .or_else(|| specs.first()),
        Lens::Facing(facing) => specs.iter().find(|c| c.facing == *facing),
        Lens::Id(id) => specs.iter().find(|c| c.camera_id == *id),
    }
}

fn await_probe_video_codec(
    hw: &mut Camera,
    cam: &mut Camera,
    endpoint: StreamEndpoint,
) -> Result<VideoCodec> {
    let (frame_tx, frame_rx) = mpsc::channel::<VideoCodec>();
    let mut wfd = ActiveWfd::spawn(endpoint, None, move |au| {
        let _ = frame_tx.send(au.codec);
    });
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut got_codec = None;
    while Instant::now() < deadline {
        hw.pump()?;
        cam.pump()?;
        let _ = cam.drain_notifications();
        if let Ok(codec) = frame_rx.try_recv() {
            got_codec = Some(codec);
            break;
        }
        if wfd.is_done() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    wfd.stop_and_join();
    got_codec.ok_or_else(|| "已连接相机视频流但超时未收到视频帧".into())
}

/// Query camera versions and capabilities or test a lens through the native
/// association, configuration, and WFD RTSP video frame flow.
pub fn probe(
    identity: DidShort,
    name: &str,
    peer: SocketAddr,
    bundle: &IdentityCertBundle,
    hardware: Option<&str>,
    lens: Option<Lens<'_>>,
) -> Result<Value> {
    let _guard = if lens.is_some() {
        Some(
            CAMERA_SESSION_LOCK
                .try_lock()
                .map_err(|_| "已有原生相机任务正在运行")?,
        )
    } else {
        None
    };
    let mut hw = Camera::connect(
        identity,
        name,
        peer,
        bundle,
        "com.milink.service:distributedHardware",
        lens.is_some(),
        None,
    )?;
    let info = hw.camera_info(identity)?;
    let specs = parse_lens_specs(&info)?;
    let lenses: Vec<Value> = specs.iter().map(LensSpec::to_json).collect();
    let id = pb::text(&pb::decode(&info)?, 1)
        .filter(|v| !v.is_empty())
        .ok_or("missing camera id")?;
    if hardware.is_some_and(|value| value != id) {
        return Err("camera id does not match phone".into());
    }
    let mut cam = Camera::connect(
        identity,
        name,
        peer,
        bundle,
        "com.milink.service:cameraCommand",
        false,
        None,
    )?;
    let versions = cam.call("querySupportedVersions", &json!([]))?;
    let mut report = json!({
        "versions": versions["supportedVersions"],
        "lenses": lenses,
    });

    if let Some(selected) = lens {
        if !versions["supportedVersions"]
            .as_array()
            .is_some_and(|v| v.contains(&json!(1)))
        {
            return Err("camera protocol v1 unavailable".into());
        }
        let spec = find_lens(&specs, &selected)
            .ok_or("unavailable lens")?
            .clone();
        if hw.remote.is_empty() || hw.remote != cam.remote {
            return Err("相机命令与硬件服务的设备标识不一致".into());
        }

        let mut association = HardwareReply::Unconfirmed;
        let mut stream_info: Option<(StreamEndpoint, VideoCodec)> = None;
        let opened = (|| -> Result<()> {
            let t0 = Instant::now();
            association =
                associate_and_open(&mut hw, &mut cam, identity, &info, &id, spec.camera_id)?;
            let t_cfg = Instant::now();
            let endpoint = cam.configure(&spec, peer.ip(), &mut hw)?;
            println!(
                "<- camera configure done after {:.2?} (total {:.2?})",
                t_cfg.elapsed(),
                t0.elapsed()
            );
            let t_wfd = Instant::now();
            let codec = await_probe_video_codec(&mut hw, &mut cam, endpoint)?;
            println!(
                "<- camera WFD first frame done after {:.2?} (total {:.2?})",
                t_wfd.elapsed(),
                t0.elapsed()
            );
            stream_info = Some((endpoint, codec));
            Ok(())
        })();

        let closed = cam.close();
        drop(cam);
        let released = release_hardware(&mut hw, identity, name, peer, bundle, &info);
        let release_confirmed = finish_test(opened, closed, released)?;
        report["testedCameraId"] = json!(spec.camera_id);
        report["associationConfirmed"] = json!(association == HardwareReply::Completed);
        report["releaseConfirmed"] = json!(release_confirmed);
        if let Some((endpoint, codec)) = stream_info {
            report["videoFrameReceived"] = json!(true);
            report["videoCodec"] = json!(match codec {
                VideoCodec::H264 => "h264",
                VideoCodec::Hevc => "hevc",
            });
            report["streamWidth"] = json!(endpoint.width);
            report["streamHeight"] = json!(endpoint.height);
        }
    }
    Ok(report)
}

// Only reconnect for cleanup when the original transport died. Never replay open.
fn recover_release(
    result: Result<HardwareReply>,
    retry: impl FnOnce() -> Result<HardwareReply>,
) -> Result<HardwareReply> {
    if let Err(error) = &result
        && (error.is::<std::io::Error>()
            || matches!(
                error.downcast_ref::<EndpointError>(),
                Some(EndpointError::Session(SessionError::Unreachable(_)))
            ))
    {
        return retry();
    }
    result
}

fn finish_test(
    opened: Result<()>,
    closed: Result<()>,
    released: Result<HardwareReply>,
) -> Result<bool> {
    let confirmed = matches!(released, Ok(HardwareReply::Completed));
    let mut errors = Vec::new();
    if let Err(error) = opened {
        errors.push(error.to_string());
    }
    if let Err(error) = closed {
        errors.push(format!("关闭未确认（{error}）。"));
    }
    if let Err(error) = released {
        errors.push(format!("硬件释放失败（{error}）。"));
    } else if !errors.is_empty() {
        errors.push(
            if confirmed {
                "手机已确认硬件释放。"
            } else {
                "手机未确认硬件释放。"
            }
            .to_owned(),
        );
    }
    if errors.is_empty() {
        Ok(confirmed)
    } else {
        Err(errors.concat().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn reports_only_camera_capabilities() {
        let mut info = Encoder::new();
        info.text(1, "private-id").text(
            6,
            r#"{"attr":[{"facing":"front","cameraId":7,"character":{"preview":{"sizes":[{"width":1280,"height":720}],"fps":[{"upper":30}]}}}]}"#,
        );
        assert_eq!(
            lens_list(info.as_slice()).unwrap(),
            vec![json!({"cameraId":7,"facing":"front","sizes":["1280×720"],"maxFps":30})]
        );
        assert!(lens_list(&[]).is_err());
    }

    #[test]
    fn auto_lens_prefers_front_then_falls_back_to_first() {
        let back = LensSpec {
            camera_id: 0,
            facing: "back".to_owned(),
            orientation: 90,
            sizes: vec![(1920, 1080)],
            max_fps: Some(30),
        };
        let front = LensSpec {
            camera_id: 1,
            facing: "front".to_owned(),
            orientation: 270,
            sizes: vec![(1920, 1080)],
            max_fps: Some(30),
        };
        assert_eq!(
            find_lens(&[back.clone(), front], &Lens::Auto).map(|l| l.camera_id),
            Some(1)
        );
        assert_eq!(
            find_lens(&[back], &Lens::Auto).map(|l| l.camera_id),
            Some(0)
        );
    }

    #[test]
    fn local_ts_broadcaster_serves_http_mp2t_on_loopback() {
        let broadcaster = LocalTsBroadcaster::start().unwrap();
        let addr = broadcaster
            .url()
            .strip_prefix("http://")
            .and_then(|s| s.strip_suffix("/camera.ts"))
            .unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client
            .write_all(b"GET /camera.ts HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap();

        let mut header_buf = [0_u8; 256];
        let n = client.read(&mut header_buf).unwrap();
        let head = String::from_utf8_lossy(&header_buf[..n]);
        assert!(
            head.starts_with("HTTP/1.1 200 OK"),
            "unexpected head: {head}"
        );
        assert!(head.contains("video/mp2t"));

        let mut ts_pkt = [0_u8; TS_PACKET_LEN];
        ts_pkt[0] = TS_SYNC_BYTE;
        ts_pkt[1] = 0x41;
        ts_pkt[2] = 0x00;
        ts_pkt[3] = 0x10;
        broadcaster.push_ts(&ts_pkt);

        let mut payload = [0_u8; TS_PACKET_LEN];
        client.read_exact(&mut payload).unwrap();
        assert_eq!(payload, ts_pkt);
    }

    #[test]
    fn selects_preferred_stream_resolution_and_orientation() {
        let mut info = Encoder::new();
        info.text(1, "cam-hw").text(
            6,
            r#"{"attr":[
                {"facing":"back","cameraId":0,"orientation":90,"character":{"preview":{"sizes":[{"width":1280,"height":720},{"width":1920,"height":1080}],"fps":[{"upper":30}]}}},
                {"facing":"front","cameraId":1,"character":{"preview":{"sizes":[{"width":1280,"height":720},{"width":640,"height":480}],"fps":[{"upper":30}]}}}
            ]}"#,
        );
        let specs = parse_lens_specs(info.as_slice()).unwrap();
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].orientation, 90);
        assert_eq!(specs[0].preferred_stream_size(), (1920, 1080));
        assert_eq!(specs[1].orientation, 270);
        assert_eq!(specs[1].preferred_stream_size(), (1280, 720));
    }

    #[test]
    fn parses_configure_endpoint_and_callbacks() {
        let reply = json!({
            "cameraId": 1,
            "code": 0,
            "ip": "192.168.1.6",
            "port": 8236,
            "outputStreams": [{"width": 1920, "height": 1080, "type": 5}]
        });
        let ep =
            parse_configure_endpoint(&reply, IpAddr::V4(Ipv4Addr::LOCALHOST), (1280, 720)).unwrap();
        assert_eq!(ep.addr, "192.168.1.6:8236".parse::<SocketAddr>().unwrap());
        assert_eq!((ep.width, ep.height), (1920, 1080));

        let orient = json!({
            "jsonrpc": "2.0",
            "method": "CameraCallback@123.onCustomCallback",
            "params": ["deviceOrientation", 90, 0, null]
        });
        assert_eq!(
            parse_camera_callback(&orient),
            Some(CameraCallback::Orientation(90))
        );
        let disc = json!({
            "jsonrpc": "2.0",
            "method": "CameraCallback@123.onDisconnected",
            "params": []
        });
        assert!(matches!(
            parse_camera_callback(&disc),
            Some(CameraCallback::Disconnected(_))
        ));
    }

    #[test]
    fn only_queries_use_request_envelopes() {
        for device_type in [4_u64, 14, 21] {
            for action in [QUERY, ASSOCIATE, REASSOCIATE, RELEASE] {
                let bytes = hardware_packet(
                    DidShort::from_bytes([1, 2, 3, 4]),
                    device_type,
                    action,
                    (action != QUERY).then_some(b"cam"),
                    1,
                );
                let packet = pb::decode(&bytes).unwrap();
                assert_eq!(pb::text(&packet, 2).unwrap(), "01020304");
                assert_eq!(pb::varint(&packet, 6), (action == QUERY).then_some(1));
                assert_eq!(pb::varint(&packet, 5), (action == QUERY).then_some(1));
                let command = pb::decode(pb::bytes(&packet, 8).unwrap()).unwrap();
                assert_eq!(pb::varint(&command, 2), Some(action));
                assert_eq!(pb::varint(&command, 4), Some(device_type));
                assert_eq!(pb::bytes(&command, 7).is_some(), action != QUERY);
            }
        }
    }

    #[test]
    fn only_transport_failure_reconnects_for_cleanup() {
        let error = EndpointError::Session(SessionError::Unreachable(17));
        let result = recover_release(Err(error.into()), || Ok(HardwareReply::Completed));
        assert_eq!(result.unwrap(), HardwareReply::Completed);
        assert!(recover_release(Err("denied".into()), || panic!()).is_err());
        assert_eq!(
            recover_release(Ok(HardwareReply::Completed), || panic!()).unwrap(),
            HardwareReply::Completed
        );
    }

    #[test]
    fn reassociation_requires_a_matching_callback() {
        let mut inner = Encoder::new();
        inner.varint(2, 12).varint(8, SUCCESS);
        let mut packet = Encoder::new();
        packet.text(4, CATEGORY).bytes(8, inner.as_slice());
        assert_eq!(
            hardware_reply(packet.as_slice(), REASSOCIATE, 1).unwrap(),
            Some(HardwareReply::Completed)
        );
        assert_eq!(
            hardware_reply(packet.as_slice(), ASSOCIATE, 1).unwrap(),
            None
        );
        assert!(
            check_camera_result("open", &json!({"code":-20006}))
                .unwrap_err()
                .is::<NoAssociation>()
        );
        assert!(
            !check_camera_result("open", &json!({"code":-20001}))
                .unwrap_err()
                .is::<NoAssociation>()
        );
    }

    #[test]
    fn cleanup_status_survives_an_open_error() {
        let opened = check_camera_result("open", &json!({"code": -20006}));
        let error = finish_test(
            opened,
            Err("timeout".into()),
            Ok(HardwareReply::Unconfirmed),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("-20006"));
        assert!(!error.contains("镜头未打开"));
        assert!(error.contains("关闭未确认"));
        assert!(error.contains("未确认硬件释放"));
        assert!(!finish_test(Ok(()), Ok(()), Ok(HardwareReply::Unconfirmed)).unwrap());
        assert!(finish_test(Ok(()), Ok(()), Ok(HardwareReply::Completed)).unwrap());
    }

    #[test]
    fn explicit_rejection_is_terminal() {
        let mut inner = Encoder::new();
        inner.varint(2, ASSOCIATE + 1).varint(8, 8);
        let mut packet = Encoder::new();
        packet.text(4, CATEGORY).bytes(8, inner.as_slice());
        assert!(hardware_reply(packet.as_slice(), ASSOCIATE, 1).is_err());
    }

    #[test]
    fn delivery_is_not_association_or_lens_access() {
        let mut packet = Encoder::new();
        packet
            .text(4, CATEGORY)
            .varint(5, 2)
            .varint(6, 2)
            .varint(7, 1);
        let reply = |action, seq| hardware_reply(packet.as_slice(), action, seq).unwrap();
        assert_eq!(reply(ASSOCIATE, 1), None);
        assert_eq!(reply(QUERY, 2), None);
        assert_eq!(reply(ASSOCIATE, 2), None);
        let mut packet = Encoder::new();
        packet.text(4, CATEGORY).varint(5, 9);
        let mut inner = Encoder::new();
        inner.varint(2, ASSOCIATE + 1).varint(8, SUCCESS);
        packet.bytes(8, inner.as_slice());
        assert_eq!(
            hardware_reply(packet.as_slice(), ASSOCIATE, 2).unwrap(),
            Some(HardwareReply::Completed)
        );
        assert_eq!(hardware_reply(packet.as_slice(), RELEASE, 2).unwrap(), None);
        assert!(
            check_camera_result("open", &json!({"code":-20006}))
                .unwrap_err()
                .to_string()
                .contains("-20006")
        );
        assert!(check_camera_result("open", &json!({})).is_err());
        check_camera_result("open", &json!({"code":0})).unwrap();
    }

    #[test]
    fn query_reply_without_packet_type_or_seq_echo_is_accepted() {
        let mut hardware = Encoder::new();
        hardware.varint(4, CAMERA_TYPE).text(1, "camera-id");
        let mut inner = Encoder::new();
        inner.varint(2, QUERY + 1).bytes(7, hardware.as_slice());
        let mut packet = Encoder::new();
        packet.text(4, CATEGORY).bytes(8, inner.as_slice());
        assert!(matches!(
            hardware_reply(packet.as_slice(), QUERY, 99).unwrap(),
            Some(HardwareReply::Camera(_))
        ));

        // The reference implementation accepts the two success statuses for
        // the association response; older HyperOS builds use 5.
        let mut inner = Encoder::new();
        inner.varint(2, ASSOCIATE + 1).varint(8, 5);
        let mut packet = Encoder::new();
        packet.text(4, CATEGORY).bytes(8, inner.as_slice());
        assert_eq!(
            hardware_reply(packet.as_slice(), ASSOCIATE, 1).unwrap(),
            Some(HardwareReply::Completed)
        );
    }

    #[test]
    fn hardware_query_starts_retrying_before_the_reference_interval() {
        assert_eq!(hardware_query_retry_delay(0), Duration::from_millis(300));
        assert_eq!(hardware_query_retry_delay(1), Duration::from_millis(600));
        assert_eq!(hardware_query_retry_delay(2), Duration::from_millis(1000));
        assert_eq!(hardware_query_retry_delay(9), Duration::from_millis(1500));
    }
}
