//! Wi-Fi Display 1.0 (`MiPlay` WFD) RTSP/1.0 client and video receiver.
//!
//! Connects to the phone's `port` announced in `ProtoScreenConfigurationChanged`
//! (or `ProtoMirrorPort`), negotiates WFD `M1..M7` over TCP RTSP/1.0, and demuxes
//! the incoming `MP2T` RTP stream into [`VideoAccessUnit`]s.

use std::collections::BTreeMap;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::audio::AudioAccessUnit;
use crate::ts_demux::{MediaAccessUnit, TsDemuxer, VideoAccessUnit, parse_rtp_packet};

/// Idle iteration budget. Windows blocks in the RTSP TCP read for this slice
/// before draining RTP, so keep it short there; the Unix path polls both
/// sockets and a longer slice is harmless.
#[cfg(windows)]
const READ_SLICE: Duration = Duration::from_millis(3);
#[cfg(not(windows))]
const READ_SLICE: Duration = Duration::from_millis(20);
const USER_AGENT: &str = "stagefright/1.1 (Linux;Android 4.1)";

/// Transport mode requested / active on the RTSP media stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtpTransport {
    /// RTP-over-RTSP TCP interleaved framing (`$ <ch> <len_be16>`).
    TcpInterleaved,
    /// Unicast UDP RTP on a locally bound UDP port.
    UdpUnicast {
        /// Local bound UDP port advertised to the WFD source.
        local_port: u16,
    },
}

/// Configuration for connecting to a peer's `MiPlay` WFD RTSP server.
#[derive(Debug, Clone)]
pub struct WfdConfig {
    /// Target TCP socket address (`peer_ip:mirror_port`).
    pub server: SocketAddr,
    /// TCP connect & handshake timeout.
    pub connect_timeout: Duration,
    /// Prefer TCP interleaved RTP over UDP unicast (recommended over LAN/NAT).
    pub prefer_tcp_interleaved: bool,
    /// Optional `MiPlay` authentication string sent if negotiated.
    pub auth_key: Option<String>,
    /// Optional `(width, height)` cap advertised in `wfd_video_formats` so
    /// source-side hardware encoders match a pre-configured surface size.
    pub preferred_video_size: Option<(u32, u32)>,
    /// When `true`, emits raw `MP2T` payload bytes via [`WfdEvent::TransportStream`]
    /// for zero-transcode local loopback forwarding (for example, OBS Media Source).
    pub emit_raw_ts: bool,
}

/// Events surfaced during WFD RTSP streaming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WfdEvent {
    /// RTSP `PLAY` succeeded and media streaming started.
    Playing {
        /// Active RTP transport mode.
        transport: RtpTransport,
        /// Presentation URL negotiated in `wfd_presentation_URL`.
        presentation_url: String,
    },
    /// Server requested or reported encryption parameters (`wfd_encry_key`/`iv`).
    EncryptionParams {
        /// `wfd_type_encryp` value.
        enc_type: String,
    },
    /// Demuxed H.264 or HEVC access unit ready for `VideoToolbox` decoding.
    Video(VideoAccessUnit),
    /// Demuxed audio packet for the host audio output.
    Audio(AudioAccessUnit),
    /// Raw MPEG-2 Transport Stream bytes unwrapped from RTP when `emit_raw_ts` is enabled.
    TransportStream(Vec<u8>),
}

/// Errors returned by the WFD RTSP client.
#[derive(Debug, thiserror::Error)]
pub enum WfdError {
    /// Underlying socket I/O error.
    #[error("WFD RTSP I/O error: {0}")]
    Io(#[from] io::Error),
    /// Remote closed the RTSP TCP control socket cleanly or abruptly.
    #[error("WFD RTSP connection closed by peer")]
    Closed,
    /// Peer returned a non-200 RTSP status or malformed response.
    #[error("WFD RTSP protocol error: {0}")]
    Protocol(String),
    /// Handshake timed out waiting for `PLAY`.
    #[error("WFD RTSP handshake timed out")]
    Timeout,
}

impl WfdError {
    /// Whether reconnecting the RTSP control stream may recover the session.
    ///
    /// Windows surface a peer TCP reset as `WSAECONNRESET` (`ConnectionReset`).
    /// A `HyperOS` mirror session can replace its WFD control connection while
    /// the cast control channel remains alive, so the caller may reconnect to
    /// the same RTSP server without reopening the whole mirror session.
    #[must_use]
    pub fn is_recoverable(&self) -> bool {
        match self {
            Self::Io(error) => matches!(
                error.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::Interrupted
            ),
            Self::Closed | Self::Timeout => true,
            Self::Protocol(_) => false,
        }
    }
}

#[derive(Debug)]
enum RtspMessage {
    Request {
        method: String,
        headers: BTreeMap<String, String>,
        body: String,
    },
    Response {
        status: u16,
        reason: String,
        headers: BTreeMap<String, String>,
        #[cfg(test)]
        body: String,
    },
}

#[derive(Debug)]
enum IncomingItem {
    Rtsp(RtspMessage),
    Interleaved { channel: u8, payload: Vec<u8> },
}

struct RtspReader {
    buf: Vec<u8>,
}

impl RtspReader {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    fn next_item(&mut self) -> Result<Option<IncomingItem>, WfdError> {
        loop {
            if self.buf.is_empty() {
                return Ok(None);
            }
            if self.buf[0] == b'$' {
                if self.buf.len() < 4 {
                    return Ok(None);
                }
                let channel = self.buf[1];
                let len = usize::from(u16::from_be_bytes([self.buf[2], self.buf[3]]));
                if self.buf.len() < 4 + len {
                    return Ok(None);
                }
                let payload = self.buf[4..4 + len].to_vec();
                self.buf.drain(..4 + len);
                return Ok(Some(IncomingItem::Interleaved { channel, payload }));
            }
            // Trim leading stray CRLFs between messages.
            if self.buf.starts_with(b"\r\n") {
                self.buf.drain(..2);
                continue;
            }
            let Some(hdr_end) = find_header_end(&self.buf) else {
                return Ok(None);
            };
            let hdr_text = String::from_utf8_lossy(&self.buf[..hdr_end]).into_owned();
            let mut lines = hdr_text.split("\r\n");
            let first = lines
                .next()
                .ok_or_else(|| WfdError::Protocol("empty RTSP start line".to_owned()))?;
            let mut headers = BTreeMap::new();
            for line in lines {
                if let Some((k, v)) = line.split_once(':') {
                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                }
            }
            let content_len = headers
                .get("content-length")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            let total = hdr_end + 4 + content_len;
            if self.buf.len() < total {
                return Ok(None);
            }
            let body = String::from_utf8_lossy(&self.buf[hdr_end + 4..total]).into_owned();
            self.buf.drain(..total);

            if first.starts_with("RTSP/") {
                let mut parts = first.splitn(3, ' ');
                let _ver = parts.next();
                let status = parts
                    .next()
                    .and_then(|s| s.parse::<u16>().ok())
                    .ok_or_else(|| WfdError::Protocol(format!("invalid status line: {first}")))?;
                let reason = parts.next().unwrap_or("").to_owned();
                return Ok(Some(IncomingItem::Rtsp(RtspMessage::Response {
                    status,
                    reason,
                    headers,
                    #[cfg(test)]
                    body,
                })));
            }
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("").to_owned();
            return Ok(Some(IncomingItem::Rtsp(RtspMessage::Request {
                method,
                headers,
                body,
            })));
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

#[cfg(unix)]
fn wait_for_stream_data(tcp: &TcpStream, udp: &UdpSocket) -> io::Result<(bool, bool)> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut sockets = [
        PollFd::new(tcp, PollFlags::IN),
        PollFd::new(udp, PollFlags::IN),
    ];
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: i64::from(READ_SLICE.subsec_nanos()),
    };
    match poll(&mut sockets, Some(&timeout)) {
        // Let the TCP read report EOF or the socket error on HUP/ERR.
        Ok(_) => Ok((
            !sockets[0].revents().is_empty(),
            !sockets[1].revents().is_empty(),
        )),
        Err(rustix::io::Errno::INTR) => Ok((false, false)),
        Err(error) => Err(error.into()),
    }
}

/// Runs a blocking WFD RTSP/1.0 mirror receiver loop until `stop` becomes `true` or the
/// peer closes the stream.
pub fn run_wfd_client(
    config: &WfdConfig,
    stop: &AtomicBool,
    on_event: impl FnMut(WfdEvent),
) -> Result<(), WfdError> {
    run_wfd_client_with_refresh(config, stop, &AtomicBool::new(false), on_event)
}

/// Runs the receiver and consumes a keyframe request when `refresh` is set.
#[allow(clippy::too_many_lines)]
pub fn run_wfd_client_with_refresh(
    config: &WfdConfig,
    stop: &AtomicBool,
    refresh: &AtomicBool,
    mut on_event: impl FnMut(WfdEvent),
) -> Result<(), WfdError> {
    let mut tcp = TcpStream::connect_timeout(&config.server, config.connect_timeout)?;
    // Windows has no poll() in this loop: it blocks in the TCP read for
    // READ_SLICE and then drains a non-blocking UDP socket. The old 20 ms TCP
    // slice plus another 5 ms blocking UDP timeout added that much latency to
    // every idle iteration.
    tcp.set_read_timeout(Some(READ_SLICE))?;
    tcp.set_nodelay(true)?;

    let udp_sock = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))?;
    udp_sock.set_nonblocking(true)?;
    // Absorb keyframe bursts while the previous frame is handed to the decoder.
    let _ = socket2::SockRef::from(&udp_sock).set_recv_buffer_size(1024 * 1024);
    let udp_port = udp_sock.local_addr()?.port();

    let mut active_transport = if config.prefer_tcp_interleaved {
        RtpTransport::TcpInterleaved
    } else {
        RtpTransport::UdpUnicast {
            local_port: udp_port,
        }
    };

    let mut reader = RtspReader::new();
    let mut demux = TsDemuxer::new();
    let mut last_gap_request: Option<Instant> = None;
    let mut next_cseq = 1_u32;
    let mut session_id: Option<String> = None;
    let mut server_rtp_port: Option<u16> = None;
    let mut presentation_url = format!("rtsp://{}/wfd1.0/streamid=0", config.server.ip());
    let mut m2_sent = false;
    let mut setup_sent = false;
    let mut play_sent = false;
    let mut playing = false;
    let mut pending_method: Option<String> = None;
    let mut first_frame_logged = false;
    let mut first_audio_logged = false;
    let mut tcp_media_logged = false;
    let mut udp_media_logged = false;
    let mut non_rtsp_logged = false;

    let started = Instant::now();
    let mut tmp = vec![0_u8; 64 * 1024];
    let mut udp_buf = vec![0_u8; 64 * 1024];

    // Wait up to 300ms for source-initiated M1 OPTIONS; if silent, proactively send OPTIONS.
    let m2_fallback_at = started + Duration::from_millis(300);

    while !stop.load(Ordering::Relaxed) {
        if !playing && started.elapsed() > config.connect_timeout + Duration::from_secs(15) {
            return Err(WfdError::Timeout);
        }
        if playing && let Some(sess) = session_id.as_deref() {
            let manual = refresh.swap(false, Ordering::Relaxed);
            let lost_video = last_gap_request
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(500))
                && demux.take_video_gap();
            if lost_video {
                last_gap_request = Some(Instant::now());
                eprintln!("<- WFD video continuity gap, requesting IDR");
            }
            if manual || lost_video {
                let _ =
                    send_idr_request(&mut tcp, &presentation_url, take_cseq(&mut next_cseq), sess);
            }
        }

        if !m2_sent && Instant::now() >= m2_fallback_at {
            let cseq = take_cseq(&mut next_cseq);
            send_request(
                &mut tcp,
                "OPTIONS",
                "*",
                cseq,
                &[
                    ("Require", "org.wfa.wfd1.0"),
                    ("lib_version", "miplaycast_os4_release1.2 4.0.6101515"),
                ],
                "",
            )?;
            pending_method = Some("OPTIONS".to_owned());
            m2_sent = true;
        }

        #[cfg(unix)]
        let (tcp_ready, udp_ready) = wait_for_stream_data(&tcp, &udp_sock)?;
        #[cfg(not(unix))]
        let (tcp_ready, udp_ready) = (true, true);
        if tcp_ready {
            match tcp.read(&mut tmp) {
                Ok(0) => {
                    if let Some(tail) = demux.flush() {
                        on_event(WfdEvent::Video(tail));
                    }
                    return Ok(());
                }
                Ok(n) => reader.feed(&tmp[..n]),
                Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(err) => return Err(err.into()),
            }
        }

        while let Some(item) = reader.next_item()? {
            match item {
                IncomingItem::Interleaved { channel, payload } => {
                    if !tcp_media_logged {
                        tcp_media_logged = true;
                        let head_len = payload.len().min(16);
                        eprintln!(
                            "<- WFD TCP interleaved ch={channel} len={} head={:02x?}",
                            payload.len(),
                            &payload[..head_len]
                        );
                    }
                    if channel == 0 {
                        if config.emit_raw_ts {
                            let ts = parse_rtp_packet(&payload)
                                .map_or(payload.as_slice(), |rtp| rtp.payload);
                            if !ts.is_empty() {
                                on_event(WfdEvent::TransportStream(ts.to_vec()));
                            }
                        }
                        emit_media(
                            demux.push_media_packet(&payload),
                            &mut first_frame_logged,
                            &mut first_audio_logged,
                            &mut on_event,
                        );
                    }
                }
                IncomingItem::Rtsp(RtspMessage::Request {
                    method,
                    headers,
                    body,
                    ..
                }) => {
                    if method == "OPTIONS" {
                        eprintln!("<- WFD server OPTIONS headers={headers:?}");
                    } else if method == "SET_PARAMETER" {
                        eprintln!(
                            "<- WFD server SET_PARAMETER: {}",
                            body.trim().replace("\r\n", " | ")
                        );
                    }
                    let req_cseq = headers
                        .get("cseq")
                        .cloned()
                        .unwrap_or_else(|| "1".to_owned());
                    let resp_body = handle_server_request(
                        &method,
                        &body,
                        active_transport,
                        udp_port,
                        config.preferred_video_size,
                        &mut presentation_url,
                        &mut on_event,
                    );
                    send_ok_response(
                        &mut tcp,
                        &req_cseq,
                        &resp_body.extra_headers,
                        &resp_body.body,
                    )?;

                    if method == "OPTIONS" && !m2_sent {
                        let cseq = take_cseq(&mut next_cseq);
                        send_request(
                            &mut tcp,
                            "OPTIONS",
                            "*",
                            cseq,
                            &[
                                ("Require", "org.wfa.wfd1.0"),
                                ("lib_version", "miplaycast_os4_release1.2 4.0.6101515"),
                            ],
                            "",
                        )?;
                        pending_method = Some("OPTIONS".to_owned());
                        m2_sent = true;
                    } else if method == "SET_PARAMETER"
                        && body.contains("wfd_trigger_method: SETUP")
                        && !setup_sent
                    {
                        send_setup(
                            &mut tcp,
                            &presentation_url,
                            take_cseq(&mut next_cseq),
                            active_transport,
                        )?;
                        pending_method = Some("SETUP".to_owned());
                        setup_sent = true;
                    } else if method == "SET_PARAMETER"
                        && body.contains("wfd_trigger_method: TEARDOWN")
                    {
                        return Ok(());
                    }
                }
                IncomingItem::Rtsp(RtspMessage::Response {
                    status,
                    reason,
                    headers,
                    ..
                }) => {
                    // Keyframe requests are advisory and do not participate in the handshake.
                    let Some(method) = pending_method.take() else {
                        continue;
                    };
                    if status == 461
                        && method == "SETUP"
                        && matches!(active_transport, RtpTransport::TcpInterleaved)
                    {
                        // Server rejected TCP interleaved; retry SETUP with UDP unicast.
                        active_transport = RtpTransport::UdpUnicast {
                            local_port: udp_port,
                        };
                        send_setup(
                            &mut tcp,
                            &presentation_url,
                            take_cseq(&mut next_cseq),
                            active_transport,
                        )?;
                        pending_method = Some("SETUP".to_owned());
                        continue;
                    }
                    if status >= 300 {
                        return Err(WfdError::Protocol(format!(
                            "RTSP {method:?} failed: {status} {reason}"
                        )));
                    }
                    if let Some(sess) = headers.get("session") {
                        let clean = sess.split(';').next().unwrap_or(sess).trim().to_owned();
                        if !clean.is_empty() {
                            session_id = Some(clean);
                        }
                    }
                    if let Some(tr) = headers.get("transport") {
                        if tr.contains("UDP") {
                            active_transport = RtpTransport::UdpUnicast {
                                local_port: udp_port,
                            };
                        }
                        if let Some(p) = parse_server_rtp_port(tr) {
                            server_rtp_port = Some(p);
                        }
                    }
                    if method == "SETUP" && !play_sent {
                        eprintln!(
                            "<- WFD SETUP {status} transport={:?} session={:?}",
                            headers.get("transport"),
                            headers.get("session")
                        );
                        if matches!(active_transport, RtpTransport::UdpUnicast { .. })
                            && let Some(p) = server_rtp_port
                        {
                            let _ = udp_sock.send_to(
                                &[0x80, 0x21, 0x00, 0x00],
                                SocketAddr::new(config.server.ip(), p),
                            );
                        }
                        let sess = session_id.clone().unwrap_or_else(|| "0".to_owned());
                        let cseq = take_cseq(&mut next_cseq);
                        send_request(
                            &mut tcp,
                            "PLAY",
                            &presentation_url,
                            cseq,
                            &[("Session", &sess)],
                            "",
                        )?;
                        pending_method = Some("PLAY".to_owned());
                        play_sent = true;
                    } else if method == "PLAY" {
                        eprintln!("<- WFD PLAY {status}");
                        if matches!(active_transport, RtpTransport::UdpUnicast { .. })
                            && let Some(p) = server_rtp_port
                        {
                            let _ = udp_sock.send_to(
                                &[0x80, 0x21, 0x00, 0x00],
                                SocketAddr::new(config.server.ip(), p),
                            );
                        }
                        playing = true;
                        on_event(WfdEvent::Playing {
                            transport: active_transport,
                            presentation_url: presentation_url.clone(),
                        });
                        if let Some(sess) = session_id.as_deref() {
                            let cseq = take_cseq(&mut next_cseq);
                            let _ = send_idr_request(&mut tcp, &presentation_url, cseq, sess);
                        }
                    }
                }
            }
        }

        if playing
            && !non_rtsp_logged
            && reader.buf.len() >= 32
            && reader.buf[0] != b'$'
            && !reader.buf.starts_with(b"RTSP/")
            && !reader.buf.starts_with(b"SET_PARAMETER")
            && !reader.buf.starts_with(b"GET_PARAMETER")
            && !reader.buf.starts_with(b"OPTIONS")
        {
            non_rtsp_logged = true;
            let head_len = reader.buf.len().min(16);
            eprintln!(
                "<- WFD non-$ TCP buffer ({} bytes): {:02x?}",
                reader.buf.len(),
                &reader.buf[..head_len]
            );
        }

        if !udp_ready {
            continue;
        }
        // Bound the drain so a burst of RTP cannot starve RTSP control or teardown.
        for _ in 0..64 {
            match udp_sock.recv_from(&mut udp_buf) {
                Ok((len, from)) if len > 0 => {
                    if !udp_media_logged {
                        udp_media_logged = true;
                        let head_len = len.min(16);
                        eprintln!(
                            "<- WFD UDP packet from {from} len={len} head={:02x?}",
                            &udp_buf[..head_len]
                        );
                    }
                    if config.emit_raw_ts {
                        let pkt = &udp_buf[..len];
                        let ts = parse_rtp_packet(pkt).map_or(pkt, |rtp| rtp.payload);
                        if !ts.is_empty() {
                            on_event(WfdEvent::TransportStream(ts.to_vec()));
                        }
                    }
                    emit_media(
                        demux.push_media_packet(&udp_buf[..len]),
                        &mut first_frame_logged,
                        &mut first_audio_logged,
                        &mut on_event,
                    );
                }
                Ok(_) | Err(_) => break,
            }
        }
    }

    if let Some(sess) = session_id {
        let cseq = take_cseq(&mut next_cseq);
        if send_request(
            &mut tcp,
            "TEARDOWN",
            &presentation_url,
            cseq,
            &[("Session", &sess)],
            "",
        )
        .is_ok()
        {
            let teardown_deadline = Instant::now() + Duration::from_millis(500);
            'teardown: while Instant::now() < teardown_deadline {
                match tcp.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        reader.feed(&tmp[..n]);
                        while let Ok(Some(item)) = reader.next_item() {
                            if let IncomingItem::Rtsp(RtspMessage::Response { .. }) = item {
                                break 'teardown;
                            }
                        }
                    }
                    Err(err)
                        if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        }
        let _ = tcp.shutdown(std::net::Shutdown::Write);
    }
    Ok(())
}

fn emit_media(
    units: Vec<MediaAccessUnit>,
    first_frame_logged: &mut bool,
    first_audio_logged: &mut bool,
    on_event: &mut impl FnMut(WfdEvent),
) {
    for unit in units {
        match unit {
            MediaAccessUnit::Video(au) => {
                if !*first_frame_logged {
                    *first_frame_logged = true;
                    eprintln!(
                        "<- WFD first frame {:?} key={} bytes={}",
                        au.codec,
                        au.is_keyframe,
                        au.annex_b.len()
                    );
                }
                on_event(WfdEvent::Video(au));
            }
            MediaAccessUnit::Audio(au) => {
                if !*first_audio_logged {
                    *first_audio_logged = true;
                    eprintln!(
                        "<- WFD first audio {:?} {} Hz, {} channels",
                        au.codec, au.sample_rate, au.channels
                    );
                }
                on_event(WfdEvent::Audio(au));
            }
        }
    }
}

fn send_idr_request(tcp: &mut TcpStream, url: &str, cseq: u32, session: &str) -> io::Result<()> {
    send_request(
        tcp,
        "SET_PARAMETER",
        url,
        cseq,
        &[("Session", session), ("Content-Type", "text/parameters")],
        "wfd_idr_request\r\n",
    )
}

struct ServerReply {
    extra_headers: Vec<(&'static str, &'static str)>,
    body: String,
}

fn handle_server_request(
    method: &str,
    body: &str,
    transport: RtpTransport,
    udp_port: u16,
    preferred_video_size: Option<(u32, u32)>,
    presentation_url: &mut String,
    on_event: &mut impl FnMut(WfdEvent),
) -> ServerReply {
    match method {
        "OPTIONS" => ServerReply {
            extra_headers: vec![("Public", "org.wfa.wfd1.0, GET_PARAMETER, SET_PARAMETER")],
            body: String::new(),
        },
        "GET_PARAMETER" => {
            if body.trim().is_empty() {
                return ServerReply {
                    extra_headers: Vec::new(),
                    body: String::new(),
                };
            }
            let reply = format_get_parameter_reply(body, transport, udp_port, preferred_video_size);
            ServerReply {
                extra_headers: vec![("Content-Type", "text/parameters")],
                body: reply,
            }
        }
        "SET_PARAMETER" => {
            for line in body.lines().map(str::trim) {
                if let Some(rest) = line.strip_prefix("wfd_presentation_URL:") {
                    let first_url = rest.split_whitespace().next().unwrap_or("").trim();
                    if first_url.starts_with("rtsp://") {
                        presentation_url.clear();
                        presentation_url.push_str(first_url);
                    }
                } else if let Some(rest) = line.strip_prefix("wfd_type_encryp:") {
                    on_event(WfdEvent::EncryptionParams {
                        enc_type: rest.trim().to_owned(),
                    });
                }
            }
            ServerReply {
                extra_headers: vec![("Content-Type", "text/parameters")],
                body: String::new(),
            }
        }
        _ => ServerReply {
            extra_headers: Vec::new(),
            body: String::new(),
        },
    }
}

fn video_formats_line(preferred_video_size: Option<(u32, u32)>) -> &'static str {
    match preferred_video_size {
        Some((w, h)) if w <= 640 && h <= 480 => {
            "wfd_video_formats: 40 0 2 10 00000001 00000000 0000 0 0 0 0 none none\r\n"
        }
        Some((w, h)) if w <= 1280 && h <= 720 => {
            "wfd_video_formats: 40 0 2 10 00000060 00000000 0000 0 0 0 0 none none\r\n"
        }
        Some((w, h)) if w <= 1920 && h <= 1080 => {
            "wfd_video_formats: 40 0 2 10 00000180 00000000 0000 0 0 0 0 none none\r\n"
        }
        _ => "wfd_video_formats: 40 0 2 10 1ffff 1fffffff 0fff 0 0 0 0 none none\r\n",
    }
}

fn format_get_parameter_reply(
    body: &str,
    transport: RtpTransport,
    udp_port: u16,
    preferred_video_size: Option<(u32, u32)>,
) -> String {
    let rtp_line = match transport {
        RtpTransport::TcpInterleaved => {
            "wfd_client_rtp_ports: RTP/AVP/TCP;interleaved mode=play\r\n".to_owned()
        }
        RtpTransport::UdpUnicast { local_port } => {
            format!("wfd_client_rtp_ports: RTP/AVP/UDP;unicast {local_port} 0 mode=play\r\n")
        }
    };
    let mut reply = String::new();
    for req_line in body.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match req_line {
            "wfd_video_formats" => reply.push_str(video_formats_line(preferred_video_size)),
            "wfd_video_enctype" => reply.push_str("wfd_video_enctype: 1 1\r\n"),
            "wfd_video_gamuttype" => reply.push_str("wfd_video_gamuttype: 0 0\r\n"),
            "wfd_slice_codec" => reply.push_str("wfd_slice_codec: none\r\n"),
            "wfd_micc_options_v2" => reply.push_str("wfd_micc_options_v2: none\r\n"),
            "wfd_video_bitrate" => reply.push_str("wfd_video_bitrate: 8000000\r\n"),
            "wfd_current_video_info" => {
                reply.push_str("wfd_current_video_info: -1 -1 -1 -1\r\n");
            }
            "wfd_audio_codecs" => {
                reply.push_str("wfd_audio_codecs: AAC 00000001 00, LPCM 00000002 00\r\n");
            }
            // The v2 masks are ordered LPCM, AAC, AAC-ELD, MIHC, Opus. AAC mode 1 is 48 kHz stereo.
            "wfd_audio_codecs_v2" => reply.push_str("wfd_audio_codecs_v2: 0 2 0 0 0\r\n"),
            "wfd_3d_video_formats" => reply.push_str("wfd_3d_video_formats: none\r\n"),
            "wfd_content_protection" => reply.push_str("wfd_content_protection: none\r\n"),
            "wfd_content_SP_protection" => {
                reply.push_str("wfd_content_SP_protection: 0 0 0 0 0 0 0 0\r\n");
            }
            "wfd_display_edid" => reply.push_str("wfd_display_edid: none\r\n"),
            "wfd_coupled_sink" => reply.push_str("wfd_coupled_sink: 00 none\r\n"),
            "wfd_client_rtp_ports" => reply.push_str(&rtp_line),
            "wfd_tcp_enable" => {
                if matches!(transport, RtpTransport::TcpInterleaved) {
                    reply.push_str("wfd_tcp_enable: 1\r\n");
                }
            }
            "miplay_support_image" => reply.push_str("miplay_support_image: none\r\n"),
            "device_info" => reply.push_str("device_info: -1 -1 -1 -1 -1 -1 -1\r\n"),
            "wfd_buffer_capabity" => reply.push_str("wfd_buffer_capabity: 7F\r\n"),
            "wfd_uibc_capability" => reply.push_str("wfd_uibc_capability: none\r\n"),
            "wfd_standby_resume_capability" => {
                reply.push_str("wfd_standby_resume_capability: supported\r\n");
            }
            "wfd_idr_request_capability" => reply.push_str("wfd_idr_request_capability: 1\r\n"),
            "wfd_connector_type" => reply.push_str("wfd_connector_type: 07\r\n"),
            "wfd_mirror_control_enable" => {
                reply.push_str("wfd_mirror_control_enable:enable\r\n");
            }
            "wfd_support_secure_win" => reply.push_str("wfd_support_secure_win:enable\r\n"),
            _ => {}
        }
    }
    if reply.is_empty() && body.contains("wfd_client_rtp_ports") {
        reply = format!("wfd_client_rtp_ports: RTP/AVP/UDP;unicast {udp_port} 0 mode=play\r\n");
    }
    reply
}

fn send_setup(
    tcp: &mut TcpStream,
    presentation_url: &str,
    cseq: u32,
    transport: RtpTransport,
) -> io::Result<()> {
    let transport_header = match transport {
        RtpTransport::TcpInterleaved => "RTP/AVP/TCP;interleaved=0-1".to_owned(),
        RtpTransport::UdpUnicast { local_port } => {
            format!(
                "RTP/AVP/UDP;unicast;client_port={local_port}-{}",
                local_port + 1
            )
        }
    };
    send_request(
        tcp,
        "SETUP",
        presentation_url,
        cseq,
        &[("Transport", &transport_header)],
        "",
    )
}

fn parse_server_rtp_port(transport: &str) -> Option<u16> {
    for part in transport.split(';') {
        let trimmed = part.trim();
        if let Some(val) = trimmed.strip_prefix("server_port=") {
            let first = val.split('-').next().unwrap_or(val).trim();
            if let Ok(port) = first.parse::<u16>()
                && port > 0
            {
                return Some(port);
            }
        }
    }
    None
}

fn take_cseq(next: &mut u32) -> u32 {
    let v = *next;
    *next = next.saturating_add(1);
    v
}

fn send_request(
    tcp: &mut TcpStream,
    method: &str,
    target: &str,
    cseq: u32,
    extra: &[(&str, &str)],
    body: &str,
) -> io::Result<()> {
    let mut msg =
        format!("{method} {target} RTSP/1.0\r\nCSeq: {cseq}\r\nUser-Agent: {USER_AGENT}\r\n");
    for (k, v) in extra {
        msg.push_str(k);
        msg.push_str(": ");
        msg.push_str(v);
        msg.push_str("\r\n");
    }
    if !body.is_empty() {
        use std::fmt::Write as _;
        let _ = writeln!(msg, "Content-Length: {}\r", body.len());
    }
    msg.push_str("\r\n");
    msg.push_str(body);
    tcp.write_all(msg.as_bytes())?;
    tcp.flush()
}

fn send_ok_response(
    tcp: &mut TcpStream,
    cseq: &str,
    extra: &[(&str, &str)],
    body: &str,
) -> io::Result<()> {
    let mut msg = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n");
    for (k, v) in extra {
        msg.push_str(k);
        msg.push_str(": ");
        msg.push_str(v);
        msg.push_str("\r\n");
    }
    if !body.is_empty()
        || extra
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("Content-Type"))
    {
        use std::fmt::Write as _;
        let _ = writeln!(msg, "Content-Length: {}\r", body.len());
    }
    msg.push_str("\r\n");
    msg.push_str(body);
    tcp.write_all(msg.as_bytes())?;
    tcp.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::Arc;

    #[cfg(unix)]
    #[test]
    fn udp_media_wakes_stream_without_tcp_control_data() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_server_tcp, _) = listener.accept().unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let source = UdpSocket::bind("127.0.0.1:0").unwrap();
        source.send_to(b"RTP", udp.local_addr().unwrap()).unwrap();

        assert_eq!(wait_for_stream_data(&tcp, &udp).unwrap(), (false, true));
    }

    fn await_rtsp_cseq(
        sock: &mut TcpStream,
        reader: &mut RtspReader,
        expected_method: &str,
    ) -> String {
        let mut buf = [0_u8; 4096];
        loop {
            let n = sock.read(&mut buf).unwrap();
            reader.feed(&buf[..n]);
            while let Some(item) = reader.next_item().unwrap() {
                if let IncomingItem::Rtsp(RtspMessage::Request {
                    method, headers, ..
                }) = item
                    && method == expected_method
                {
                    return headers.get("cseq").unwrap().clone();
                }
            }
        }
    }

    fn await_two_idr_requests(sock: &mut TcpStream, reader: &mut RtspReader) {
        let mut buf = [0_u8; 4096];
        let mut idr_requests = 0;
        while idr_requests < 2 {
            let n = sock.read(&mut buf).unwrap();
            assert_ne!(n, 0);
            reader.feed(&buf[..n]);
            while let Some(item) = reader.next_item().unwrap() {
                if let IncomingItem::Rtsp(RtspMessage::Request {
                    method,
                    headers,
                    body,
                }) = item
                    && method == "SET_PARAMETER"
                    && body.trim() == "wfd_idr_request"
                {
                    let status = if idr_requests == 0 {
                        "451 Unsupported parameter"
                    } else {
                        "200 OK"
                    };
                    let cseq = headers.get("cseq").unwrap();
                    write!(sock, "RTSP/1.0 {status}\r\nCSeq: {cseq}\r\n\r\n").unwrap();
                    idr_requests += 1;
                }
            }
        }
    }

    fn build_sample_wfd_interleaved_packet() -> Vec<u8> {
        let mut ts = Vec::new();
        let mut pat = [0xff_u8; 188];
        pat[..17].copy_from_slice(&[
            0x47, 0x40, 0x00, 0x10, 0x00, 0x00, 0xb0, 0x0d, 0, 1, 0xc1, 0, 0, 0, 1, 0xf0, 0x00,
        ]);
        let mut pmt = [0xff_u8; 188];
        pmt[..27].copy_from_slice(&[
            0x47, 0x50, 0x00, 0x10, 0x00, 0x02, 0xb0, 0x17, 0, 1, 0xc1, 0, 0, 0xe0, 0x10, 0xf0,
            0x00, 0x1B, 0xe1, 0x01, 0xf0, 0x00, 0x0f, 0xe1, 0x10, 0xf0, 0x00,
        ]);
        let mut audio = [0xff_u8; 188];
        audio[..22].copy_from_slice(&[
            0x47, 0x41, 0x10, 0x10, 0, 0, 1, 0xc0, 0, 12, 0x80, 0, 0, 0xff, 0xf1, 0x4c, 0x80, 0x01,
            0x3f, 0xfc, 0x12, 0x34,
        ]);
        let mut v1 = [0xff_u8; 188];
        let pes1 = b"\x00\x00\x01\xe0\x00\x00\x80\x00\x00\x00\x00\x00\x01\x67\x42\x00\x1e\x00\x00\x00\x01\x65\x88";
        v1[..4].copy_from_slice(&[0x47, 0x41, 0x01, 0x10]);
        v1[4..4 + pes1.len()].copy_from_slice(pes1);
        let mut v2 = [0xff_u8; 188];
        let pes2 = b"\x00\x00\x01\xe0\x00\x00\x80\x00\x00\x00\x00\x00\x01\x41\x9a";
        v2[..4].copy_from_slice(&[0x47, 0x41, 0x01, 0x11]);
        v2[4..4 + pes2.len()].copy_from_slice(pes2);

        ts.extend_from_slice(&pat);
        ts.extend_from_slice(&pmt);
        ts.extend_from_slice(&v1);
        ts.extend_from_slice(&audio);
        ts.extend_from_slice(&v2);

        let mut rtp = vec![0x80, 33, 0, 1, 0, 0, 0, 90, 0, 0, 0, 1];
        rtp.extend_from_slice(&ts);
        let mut framed = vec![b'$', 0];
        framed.extend_from_slice(&u16::try_from(rtp.len()).unwrap().to_be_bytes());
        framed.extend_from_slice(&rtp);
        framed
    }

    #[test]
    fn wfd_loopback_streams_video_and_audio_and_requests_a_fresh_keyframe() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");

        let server_thread = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            sock.set_read_timeout(Some(Duration::from_secs(3)))
                .expect("timeout");
            let mut reader = RtspReader::new();
            let mut buf = [0_u8; 4096];

            // M1 OPTIONS from source -> client, then expect client M2 OPTIONS.
            sock.write_all(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n")
                .unwrap();
            let cseq = await_rtsp_cseq(&mut sock, &mut reader, "OPTIONS");
            sock.write_all(format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n\r\n").as_bytes())
                .unwrap();

            // M3 GET_PARAMETER
            sock.write_all(
                b"GET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 2\r\nContent-Type: text/parameters\r\nContent-Length: 39\r\n\r\nwfd_video_formats\r\nwfd_client_rtp_ports\r\n",
            )
            .unwrap();
            let n = sock.read(&mut buf).unwrap();
            reader.feed(&buf[..n]);
            let Some(IncomingItem::Rtsp(RtspMessage::Response {
                status: 200, body, ..
            })) = reader.next_item().unwrap()
            else {
                panic!("expected M3 200 OK");
            };
            assert!(body.contains("RTP/AVP/TCP;interleaved mode=play"));

            // M4 + M5 SET_PARAMETER trigger SETUP
            let m5 = format!(
                "wfd_presentation_URL: rtsp://127.0.0.1:{}/wfd1.0/streamid=0 none\r\nwfd_trigger_method: SETUP\r\n",
                addr.port()
            );
            let m5_hdr = format!(
                "SET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 3\r\nContent-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{m5}",
                m5.len()
            );
            sock.write_all(m5_hdr.as_bytes()).unwrap();

            let setup_cseq = await_rtsp_cseq(&mut sock, &mut reader, "SETUP");
            let r6 = format!(
                "RTSP/1.0 200 OK\r\nCSeq: {setup_cseq}\r\nSession: 998877;timeout=30\r\nTransport: RTP/AVP/TCP;interleaved=0-1\r\n\r\n"
            );
            sock.write_all(r6.as_bytes()).unwrap();

            let play_cseq = await_rtsp_cseq(&mut sock, &mut reader, "PLAY");
            let r7 = format!("RTSP/1.0 200 OK\r\nCSeq: {play_cseq}\r\nSession: 998877\r\n\r\n");
            sock.write_all(r7.as_bytes()).unwrap();

            // PLAY requests an IDR, and the refresh flag requests another one.
            await_two_idr_requests(&mut sock, &mut reader);

            // Stream PAT, PMT, AAC and H264 in RTP over TCP interleaved channel 0.
            sock.write_all(&build_sample_wfd_interleaved_packet())
                .unwrap();
        });

        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let mut got_play = false;
        let mut got_idr = false;
        let mut got_audio = false;
        run_wfd_client_with_refresh(
            &WfdConfig {
                server: addr,
                connect_timeout: Duration::from_secs(3),
                prefer_tcp_interleaved: true,
                auth_key: None,
                preferred_video_size: None,
                emit_raw_ts: false,
            },
            &stop,
            &AtomicBool::new(true),
            |ev| match ev {
                WfdEvent::Playing { .. } => got_play = true,
                WfdEvent::Audio(au) => {
                    assert_eq!(au.data, [0x12, 0x34]);
                    assert_eq!(au.sample_rate, 48_000);
                    got_audio = true;
                }
                WfdEvent::Video(au) if au.is_keyframe => {
                    got_idr = true;
                    stop_clone.store(true, Ordering::Relaxed);
                }
                _ => {}
            },
        )
        .expect("wfd client");

        server_thread.join().expect("server thread");
        assert!(got_play);
        assert!(got_idr);
        assert!(got_audio);
    }

    #[test]
    fn m3_get_parameter_ignores_unknown_keys_and_reports_video_capabilities() {
        let mut presentation_url = "rtsp://192.168.1.2/wfd1.0/streamid=0".to_owned();
        let req_body = "wfd_video_formats\r\nwfd_video_enctype\r\nwfd_video_bitrate\r\nwfd_current_video_info\r\nwfd_client_rtp_ports\r\nwfd_msg_type: m3rq\r\n";
        let reply = handle_server_request(
            "GET_PARAMETER",
            req_body,
            RtpTransport::TcpInterleaved,
            51000,
            None,
            &mut presentation_url,
            &mut |_| {},
        );
        assert!(reply.body.contains("wfd_video_enctype: 1 1\r\n"));
        assert!(reply.body.contains("wfd_video_bitrate: 8000000\r\n"));
        assert!(
            reply
                .body
                .contains("wfd_current_video_info: -1 -1 -1 -1\r\n")
        );
        assert!(
            reply
                .body
                .contains("wfd_client_rtp_ports: RTP/AVP/TCP;interleaved mode=play\r\n")
        );
        assert!(!reply.body.contains("wfd_msg_type"));
    }

    #[test]
    fn m3_prefers_aac_for_v2_and_keeps_legacy_audio_modes() {
        let reply = format_get_parameter_reply(
            "wfd_audio_codecs\r\nwfd_audio_codecs_v2\r\n",
            RtpTransport::TcpInterleaved,
            51000,
            None,
        );
        assert!(reply.contains("wfd_audio_codecs: AAC 00000001 00, LPCM 00000002 00\r\n"));
        assert!(reply.contains("wfd_audio_codecs_v2: 0 2 0 0 0\r\n"));
    }

    #[test]
    fn preferred_video_size_caps_wfd_video_formats_line() {
        let hd = format_get_parameter_reply(
            "wfd_video_formats\r\n",
            RtpTransport::TcpInterleaved,
            51000,
            Some((1280, 720)),
        );
        assert!(hd.contains("00000060 00000000 0000"));
        let fhd = format_get_parameter_reply(
            "wfd_video_formats\r\n",
            RtpTransport::TcpInterleaved,
            51000,
            Some((1920, 1080)),
        );
        assert!(fhd.contains("00000180 00000000 0000"));
    }

    #[test]
    fn parse_server_rtp_port_parses_single_and_range() {
        assert_eq!(
            parse_server_rtp_port(
                "RTP/AVP/UDP;unicast;client_port=51360-51361;server_port=34144-34145"
            ),
            Some(34144)
        );
        assert_eq!(
            parse_server_rtp_port("RTP/AVP/UDP;unicast;server_port=5000"),
            Some(5000)
        );
        assert_eq!(parse_server_rtp_port("RTP/AVP/TCP;interleaved=0-1;"), None);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn teardown_waits_for_200_response_before_closing() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let (done_tx, done_rx) = std::sync::mpsc::channel();

        let server_thread = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut reader = RtspReader::new();
            let mut buf = [0_u8; 4096];

            // M1 OPTIONS
            sock.write_all(b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n")
                .unwrap();
            loop {
                let n = sock.read(&mut buf).unwrap();
                reader.feed(&buf[..n]);
                let mut got_opt = false;
                while let Some(item) = reader.next_item().unwrap() {
                    if let IncomingItem::Rtsp(RtspMessage::Request {
                        method, headers, ..
                    }) = item
                        && method == "OPTIONS"
                    {
                        let cseq = headers.get("cseq").cloned().unwrap_or_default();
                        sock.write_all(
                            format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n\r\n").as_bytes(),
                        )
                        .unwrap();
                        got_opt = true;
                    }
                }
                if got_opt {
                    break;
                }
            }

            // M3 + M5 trigger SETUP
            sock.write_all(
                b"GET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 2\r\nContent-Type: text/parameters\r\nContent-Length: 39\r\n\r\nwfd_video_formats\r\nwfd_client_rtp_ports\r\n",
            )
            .unwrap();
            let n = sock.read(&mut buf).unwrap();
            reader.feed(&buf[..n]);
            let _ = reader.next_item().unwrap();

            let m5 = format!(
                "wfd_presentation_URL: rtsp://127.0.0.1:{}/wfd1.0/streamid=0 none\r\nwfd_trigger_method: SETUP\r\n",
                addr.port()
            );
            sock.write_all(
                format!(
                    "SET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 3\r\nContent-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{m5}",
                    m5.len()
                )
                .as_bytes(),
            )
            .unwrap();

            let mut setup_cseq = None;
            while setup_cseq.is_none() {
                let n = sock.read(&mut buf).unwrap();
                reader.feed(&buf[..n]);
                while let Some(item) = reader.next_item().unwrap() {
                    if let IncomingItem::Rtsp(RtspMessage::Request {
                        method, headers, ..
                    }) = item
                        && method == "SETUP"
                    {
                        setup_cseq = headers.get("cseq").cloned();
                    }
                }
            }
            sock.write_all(
                format!(
                    "RTSP/1.0 200 OK\r\nCSeq: {}\r\nSession: 998877;timeout=30\r\nTransport: RTP/AVP/TCP;interleaved=0-1\r\n\r\n",
                    setup_cseq.unwrap()
                )
                .as_bytes(),
            )
            .unwrap();

            let mut play_cseq = None;
            while play_cseq.is_none() {
                let n = sock.read(&mut buf).unwrap();
                reader.feed(&buf[..n]);
                while let Some(item) = reader.next_item().unwrap() {
                    if let IncomingItem::Rtsp(RtspMessage::Request {
                        method, headers, ..
                    }) = item
                        && method == "PLAY"
                    {
                        play_cseq = headers.get("cseq").cloned();
                    }
                }
            }
            sock.write_all(
                format!(
                    "RTSP/1.0 200 OK\r\nCSeq: {}\r\nSession: 998877\r\n\r\n",
                    play_cseq.unwrap()
                )
                .as_bytes(),
            )
            .unwrap();

            let mut teardown_cseq = None;
            while teardown_cseq.is_none() {
                let n = sock.read(&mut buf).unwrap();
                assert!(n > 0, "client closed before TEARDOWN");
                reader.feed(&buf[..n]);
                while let Some(item) = reader.next_item().unwrap() {
                    if let IncomingItem::Rtsp(RtspMessage::Request {
                        method, headers, ..
                    }) = item
                        && method == "TEARDOWN"
                    {
                        teardown_cseq = headers.get("cseq").cloned();
                    }
                }
            }

            // Delay TEARDOWN 200 OK slightly to confirm client waits for response instead of
            // closing the socket immediately after writing TEARDOWN.
            std::thread::sleep(Duration::from_millis(40));
            let r_td = format!(
                "RTSP/1.0 200 OK\r\nCSeq: {}\r\nSession: 998877\r\n\r\n",
                teardown_cseq.unwrap()
            );
            let write_ok = sock.write_all(r_td.as_bytes()).is_ok();
            let eof_after_resp = matches!(sock.read(&mut buf), Ok(0) | Err(_));
            done_tx.send((write_ok, eof_after_resp)).unwrap();
        });

        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        run_wfd_client(
            &WfdConfig {
                server: addr,
                connect_timeout: Duration::from_secs(3),
                prefer_tcp_interleaved: true,
                auth_key: None,
                preferred_video_size: None,
                emit_raw_ts: false,
            },
            &stop,
            |ev| {
                if matches!(ev, WfdEvent::Playing { .. }) {
                    stop_clone.store(true, Ordering::Relaxed);
                }
            },
        )
        .expect("wfd client");

        server_thread.join().expect("server thread");
        let (write_ok, eof_after_resp) = done_rx.recv().expect("server report");
        assert!(
            write_ok,
            "client dropped TCP before receiving TEARDOWN 200 OK"
        );
        assert!(
            eof_after_resp,
            "client did not shut down write side after TEARDOWN 200 OK"
        );
    }

    #[test]
    fn connection_resets_are_recoverable_but_protocol_errors_are_not() {
        for kind in [
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionRefused,
            io::ErrorKind::TimedOut,
        ] {
            assert!(WfdError::Io(io::Error::from(kind)).is_recoverable());
        }
        assert!(WfdError::Closed.is_recoverable());
        assert!(WfdError::Timeout.is_recoverable());
        assert!(!WfdError::Protocol("RTSP 403".to_owned()).is_recoverable());
    }
}
