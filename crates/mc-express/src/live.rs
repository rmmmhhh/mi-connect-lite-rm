//! Live multi-connection TCP data plane for `ExpressChannel` file transfers.
//!
//! `ExpressDataServer` listens on an ephemeral TCP port advertised in
//! `TlvHandshake`, decrypts framed `TlvStreamlet` records arriving in any
//! order across up to 8 parallel connections, reassembles each `stream_id`
//! into a temporary file, and atomically publishes completed files without
//! overwriting existing files.
//!
//! `ExpressDataClient` connects to a peer's `ExpressDataServer`, encrypts
//! `TlvStreamlet` chunks (plus the EOF marker), and streams them across one
//! or more TCP connections.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mc_proto::express_frame::encode_streamlet_payload;
use ring::digest::{Context, SHA256};
use ring::rand::{SecureRandom as _, SystemRandom};

use crate::crypto::{CryptoError, PayloadDecoder, PayloadEncoder};
use crate::ingress::{IngressError, RecordReader};
use crate::stream::{AssemblyError, Ranges, Streamlet};

/// Default chunk size used by `ExpressDataClient` (2 MiB, matching the
/// `0x200060` Express record envelope).
pub const DEFAULT_CHUNK_SIZE: usize = 2 * 1024 * 1024;

/// Maximum chunk size accepted by `ExpressDataClient` so each encrypted
/// record stays comfortably below `MAX_RECORD_LEN`.
pub const MAX_CHUNK_SIZE: usize = 2 * 1024 * 1024;

const ACCEPT_POLL: Duration = Duration::from_millis(20);
const READ_TIMEOUT: Duration = Duration::from_millis(250);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PENDING_BYTES_PER_STREAM: usize = 8 * 1024 * 1024;
const MAX_PENDING_STREAMS: usize = 16;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Error from the live Express TCP data plane.
#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    /// I/O failure binding, connecting, reading, or writing files/sockets.
    #[error("express I/O: {0}")]
    Io(#[from] io::Error),
    /// AES-GCM key or cipher error.
    #[error(transparent)]
    Crypto(#[from] CryptoError),
    /// Framed record error.
    #[error(transparent)]
    Ingress(#[from] IngressError),
    /// Streamlet reassembly error.
    #[error(transparent)]
    Assembly(#[from] AssemblyError),
    /// Stream ID was registered twice or invalid parameters were provided.
    #[error("invalid express stream state: {0}")]
    State(&'static str),
}

/// Progress, completion, or failure notification for one Express stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// Periodic transfer progress snapshot for an active incoming file stream.
    Progress {
        /// Express stream identifier from `StreamSnd`.
        stream_id: i32,
        /// Sanitized basename of the file being received.
        filename: String,
        /// Bytes written to the temporary file so far.
        received_bytes: u64,
        /// Expected total file size in bytes (`0` if unknown).
        total_bytes: u64,
        /// Instantaneous/windowed receive rate in bytes per second.
        bytes_per_sec: u64,
    },
    /// All bytes arrived contiguously, verified, and published to `path`.
    Completed {
        /// Express stream identifier from `StreamSnd`.
        stream_id: i32,
        /// Published or reused file path inside the inbox directory.
        path: PathBuf,
        /// Total file size in bytes.
        bytes: u64,
        /// SHA-256 digest of the published file.
        sha256: [u8; 32],
        /// Whether an identical local file was reused.
        reused: bool,
    },
    /// Stream could not be completed.
    Failed {
        /// Express stream identifier.
        stream_id: i32,
        /// Human-readable reason.
        error: String,
    },
}

/// Generates a fresh 16-byte random AES-128-GCM transfer key for `TlvHandshake`.
pub fn generate_transfer_key() -> Result<[u8; 16], LiveError> {
    let mut key = [0_u8; 16];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| LiveError::Crypto(CryptoError::Encryption))?;
    Ok(key)
}

struct OwnedStreamlet {
    offset: u64,
    status: i32,
    bytes: Vec<u8>,
}

const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(180);
const RATE_WINDOW: Duration = Duration::from_millis(1500);
const MIN_RATE_SAMPLE_WINDOW: Duration = Duration::from_millis(250);

/// Sliding-window transfer rate meter with light EWMA smoothing.
///
/// Express transfers multiplex up to 8 TCP connections carrying 2 MiB encrypted
/// records, so raw 180 ms deltas spike to ~2× the real link speed whenever
/// several connections finish decrypting a chunk in the same tick. Measuring
/// over a ~1.5 s sliding window (while still emitting progress every 180 ms)
/// keeps the displayed speed accurate and steady.
struct RateMeter {
    samples: VecDeque<(Instant, u64)>,
    smoothed_bps: Option<u64>,
}

impl RateMeter {
    fn new(started_at: Instant, initial_bytes: u64) -> Self {
        let mut samples = VecDeque::with_capacity(16);
        samples.push_back((started_at, initial_bytes));
        Self {
            samples,
            smoothed_bps: None,
        }
    }

    fn reset_baseline(&mut self, now: Instant, bytes: u64) {
        self.samples.clear();
        self.samples.push_back((now, bytes));
        self.smoothed_bps = None;
    }

    fn record(&mut self, now: Instant, cumulative_bytes: u64) -> u64 {
        self.samples.push_back((now, cumulative_bytes));
        while self.samples.len() >= 2
            && self
                .samples
                .get(1)
                .is_some_and(|(ts, _)| now.saturating_duration_since(*ts) >= RATE_WINDOW)
        {
            self.samples.pop_front();
        }
        let Some(&(oldest_at, oldest_bytes)) = self.samples.front() else {
            return 0;
        };
        let elapsed = now.saturating_duration_since(oldest_at);
        if elapsed < MIN_RATE_SAMPLE_WINDOW {
            return self.smoothed_bps.unwrap_or(0);
        }
        let delta = cumulative_bytes.saturating_sub(oldest_bytes);
        let window_bps = compute_rate_bytes_per_sec(delta, elapsed);
        let smoothed = match self.smoothed_bps {
            Some(prev) => {
                // 35% new window rate + 65% previous smoothed value.
                let blended = (u128::from(window_bps) * 35 + u128::from(prev) * 65) / 100;
                u64::try_from(blended).unwrap_or(window_bps)
            }
            None => window_bps,
        };
        self.smoothed_bps = Some(smoothed);
        smoothed
    }
}

struct ActiveStream {
    temp_path: PathBuf,
    file: File,
    ranges: Ranges,
    filename: String,
    inbox_dir: PathBuf,
    expected_bytes: u64,
    received_bytes: u64,
    rate_meter: RateMeter,
    last_progress_at: Option<Instant>,
}

impl ActiveStream {
    fn abort(self) {
        drop(self.file);
        let _ = fs::remove_file(self.temp_path);
    }
}

struct ServerState {
    streams: HashMap<i32, ActiveStream>,
    pending: HashMap<i32, Vec<OwnedStreamlet>>,
    events_tx: mpsc::Sender<StreamEvent>,
    writers: Vec<(u64, Arc<Mutex<TcpStream>>)>,
    next_writer_id: u64,
    next_send_index: usize,
}

impl ServerState {
    fn register_writer(&mut self, stream: TcpStream) -> u64 {
        let id = self.next_writer_id;
        self.next_writer_id = self.next_writer_id.wrapping_add(1);
        self.writers.push((id, Arc::new(Mutex::new(stream))));
        id
    }

    fn unregister_writer(&mut self, id: u64) {
        self.writers.retain(|(wid, _)| *wid != id);
    }

    fn snapshot_writers(&self) -> Vec<Arc<Mutex<TcpStream>>> {
        self.writers.iter().map(|(_, s)| Arc::clone(s)).collect()
    }

    fn next_writer_index(&mut self, len: usize) -> usize {
        let idx = self.next_send_index % len;
        self.next_send_index = self.next_send_index.wrapping_add(1);
        idx
    }
    fn register_stream(
        &mut self,
        stream_id: i32,
        filename: &str,
        expected_bytes: u64,
        inbox_dir: &Path,
    ) -> Result<(), LiveError> {
        if self.streams.contains_key(&stream_id) {
            return Err(LiveError::State("stream_id already registered"));
        }
        fs::create_dir_all(inbox_dir)?;
        let (temp_path, file) = create_temp_file(inbox_dir, stream_id)?;
        let active = ActiveStream {
            temp_path,
            file,
            ranges: Ranges::default(),
            filename: sanitize_filename(filename),
            inbox_dir: inbox_dir.to_path_buf(),
            expected_bytes,
            received_bytes: 0,
            rate_meter: RateMeter::new(Instant::now(), 0),
            last_progress_at: None,
        };
        self.streams.insert(stream_id, active);

        if let Some(buffered) = self.pending.remove(&stream_id) {
            for item in buffered {
                self.apply_streamlet(stream_id, item.offset, item.status, &item.bytes);
            }
            // Pre-buffered chunks arrived before `start_receive`; anchor the
            // rate meter after draining them so the initial tick never divides
            // megabytes of queued data by ~1 ms.
            if let Some(active) = self.streams.get_mut(&stream_id) {
                active
                    .rate_meter
                    .reset_baseline(Instant::now(), active.received_bytes);
                active.last_progress_at = None;
            }
        }
        Ok(())
    }

    fn accept_streamlet(&mut self, streamlet: &Streamlet<'_>) {
        if self.streams.contains_key(&streamlet.id) {
            self.apply_streamlet(
                streamlet.id,
                streamlet.offset,
                streamlet.status,
                streamlet.bytes,
            );
            return;
        }
        if self.pending.len() >= MAX_PENDING_STREAMS && !self.pending.contains_key(&streamlet.id) {
            return;
        }
        let queue = self.pending.entry(streamlet.id).or_default();
        let queued_bytes: usize = queue.iter().map(|entry| entry.bytes.len()).sum();
        if queued_bytes.saturating_add(streamlet.bytes.len()) <= MAX_PENDING_BYTES_PER_STREAM {
            queue.push(OwnedStreamlet {
                offset: streamlet.offset,
                status: streamlet.status,
                bytes: streamlet.bytes.to_vec(),
            });
        }
    }

    fn apply_streamlet(&mut self, stream_id: i32, offset: u64, status: i32, bytes: &[u8]) {
        let Some(active) = self.streams.get_mut(&stream_id) else {
            return;
        };
        let piece = Streamlet {
            id: stream_id,
            offset,
            status,
            bytes,
        };
        if let Err(error) = active.ranges.accept(&piece, &mut active.file) {
            if let Some(removed) = self.streams.remove(&stream_id) {
                removed.abort();
            }
            let _ = self.events_tx.send(StreamEvent::Failed {
                stream_id,
                error: error.to_string(),
            });
            return;
        }
        active.received_bytes = active.received_bytes.saturating_add(bytes.len() as u64);

        if active.ranges.is_complete() {
            if let Some(finished) = self.streams.remove(&stream_id) {
                match publish_stream(finished) {
                    Ok((path, bytes, sha256, reused)) => {
                        let _ = self.events_tx.send(StreamEvent::Completed {
                            stream_id,
                            path,
                            bytes,
                            sha256,
                            reused,
                        });
                    }
                    Err(error) => {
                        let _ = self.events_tx.send(StreamEvent::Failed {
                            stream_id,
                            error: error.to_string(),
                        });
                    }
                }
            }
            return;
        }

        let now = Instant::now();
        let should_emit = active
            .last_progress_at
            .is_none_or(|prev| now.duration_since(prev) >= PROGRESS_EMIT_INTERVAL);
        if should_emit && active.received_bytes > 0 {
            let bytes_per_sec = active.rate_meter.record(now, active.received_bytes);
            active.last_progress_at = Some(now);
            let _ = self.events_tx.send(StreamEvent::Progress {
                stream_id,
                filename: active.filename.clone(),
                received_bytes: active.received_bytes,
                total_bytes: active.expected_bytes,
                bytes_per_sec,
            });
        }
    }

    fn cleanup_all(&mut self) {
        for (_, active) in self.streams.drain() {
            active.abort();
        }
        self.pending.clear();
    }
}

/// Multi-connection TCP server receiving encrypted `TlvStreamlet` records.
pub struct ExpressDataServer {
    port: u16,
    key: Vec<u8>,
    inbox_dir: PathBuf,
    state: Arc<Mutex<ServerState>>,
    events_rx: mpsc::Receiver<StreamEvent>,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl ExpressDataServer {
    /// Starts a live Express TCP data server bound to `bind_addr` (e.g. `"0.0.0.0:0"`).
    pub fn start(bind_addr: &str, key: &[u8], inbox_dir: PathBuf) -> Result<Self, LiveError> {
        let decoder = PayloadDecoder::new(key)?;
        fs::create_dir_all(&inbox_dir)?;
        let listener = TcpListener::bind(bind_addr)?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;

        let (events_tx, events_rx) = mpsc::channel();
        let state = Arc::new(Mutex::new(ServerState {
            streams: HashMap::new(),
            pending: HashMap::new(),
            events_tx,
            writers: Vec::new(),
            next_writer_id: 1,
            next_send_index: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));

        let accept_state = Arc::clone(&state);
        let accept_stop = Arc::clone(&stop);
        let accept_thread = thread::spawn(move || {
            accept_loop(&listener, &decoder, &accept_state, &accept_stop);
        });

        Ok(Self {
            port,
            key: key.to_vec(),
            inbox_dir,
            state,
            events_rx,
            stop,
            accept_thread: Some(accept_thread),
        })
    }

    /// TCP port bound by this server, to be advertised in `TlvHandshake`.
    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }

    /// Transfer key configured for this server.
    #[must_use]
    pub fn key(&self) -> &[u8] {
        &self.key
    }

    /// Updates the destination directory used by subsequently registered streams.
    pub fn set_inbox_dir(&mut self, inbox_dir: PathBuf) {
        self.inbox_dir = inbox_dir;
    }

    /// Registers an incoming stream announced by `TlvStreamSnd`.
    pub fn start_receive(&self, stream_id: i32, filename: &str) -> Result<(), LiveError> {
        self.start_receive_with_size(stream_id, filename, 0)
    }

    /// Registers an incoming stream with its announced total byte length for progress reporting.
    pub fn start_receive_with_size(
        &self,
        stream_id: i32,
        filename: &str,
        expected_bytes: u64,
    ) -> Result<(), LiveError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| LiveError::State("server state lock poisoned"))?;
        guard.register_stream(stream_id, filename, expected_bytes, &self.inbox_dir)
    }

    /// Cancels an in-progress inbound stream and removes its temporary file.
    ///
    /// Used when a peer retries the same file under a fresh stream id and one
    /// attempt has already completed; returns whether a stream was active.
    #[must_use]
    pub fn cancel_receive(&self, stream_id: i32) -> bool {
        let Ok(mut guard) = self.state.lock() else {
            return false;
        };
        guard.streams.remove(&stream_id).is_some_and(|active| {
            active.abort();
            true
        })
    }

    /// Non-blocking poll for completed or failed streams.
    #[must_use]
    pub fn try_recv_event(&self) -> Option<StreamEvent> {
        self.events_rx.try_recv().ok()
    }

    /// Waits up to `timeout` for the next stream event.
    #[must_use]
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<StreamEvent> {
        self.events_rx.recv_timeout(timeout).ok()
    }

    /// Number of peer TCP data sockets currently connected to this server.
    #[must_use]
    pub fn connected_peer_count(&self) -> usize {
        self.state.lock().map_or(0, |g| g.writers.len())
    }

    /// Creates a cloneable handle that can stream files to connected peers from a background thread.
    #[must_use]
    pub fn sender_handle(&self) -> ExpressServerSender {
        ExpressServerSender {
            key: self.key.clone(),
            state: Arc::clone(&self.state),
        }
    }

    /// Streams `reader` to the connected peer over accepted TCP sockets as encrypted `TlvStreamlet` records.
    pub fn send_stream(
        &self,
        stream_id: i32,
        reader: &mut impl Read,
        chunk_size: usize,
    ) -> Result<u64, LiveError> {
        self.sender_handle()
            .send_stream(stream_id, reader, chunk_size)
    }

    /// Streams `path` to the connected peer over accepted TCP sockets.
    pub fn send_file(
        &self,
        stream_id: i32,
        path: &Path,
        chunk_size: usize,
    ) -> Result<u64, LiveError> {
        self.sender_handle().send_file(stream_id, path, chunk_size)
    }
}

/// Cloneable sender handle for [`ExpressDataServer`] supporting bidirectional server-to-client transfers.
#[derive(Clone)]
pub struct ExpressServerSender {
    key: Vec<u8>,
    state: Arc<Mutex<ServerState>>,
}

impl ExpressServerSender {
    /// Streams `path` to the connected peer over accepted TCP sockets.
    pub fn send_file(
        &self,
        stream_id: i32,
        path: &Path,
        chunk_size: usize,
    ) -> Result<u64, LiveError> {
        let mut file = File::open(path)?;
        self.send_stream(stream_id, &mut file, chunk_size)
    }

    /// Streams `reader` to the connected peer over accepted TCP sockets as encrypted `TlvStreamlet` records.
    pub fn send_stream(
        &self,
        stream_id: i32,
        reader: &mut impl Read,
        chunk_size: usize,
    ) -> Result<u64, LiveError> {
        let writers = self
            .state
            .lock()
            .map_err(|_| LiveError::State("server state lock poisoned"))?
            .snapshot_writers();
        if writers.is_empty() {
            return Err(LiveError::State("no connected express data sockets"));
        }
        let encoder = PayloadEncoder::new(&self.key)?;
        let chunk_len = chunk_size.clamp(1024, MAX_CHUNK_SIZE);
        let mut buffer = vec![0_u8; chunk_len];
        let mut offset: u64 = 0;
        let mut touched = vec![false; writers.len()];

        let write_one = |record: &[u8], touched: &mut [bool]| -> Result<(), LiveError> {
            let idx = self
                .state
                .lock()
                .map_err(|_| LiveError::State("server state lock poisoned"))?
                .next_writer_index(writers.len());
            let mut sock = writers[idx]
                .lock()
                .map_err(|_| LiveError::State("express socket lock poisoned"))?;
            sock.write_all(record)?;
            touched[idx] = true;
            Ok(())
        };

        loop {
            let read = read_full_chunk(reader, &mut buffer)?;
            if read == 0 {
                break;
            }
            let status = i32::try_from(read).map_err(|_| LiveError::State("chunk exceeds i32"))?;
            let signed_offset =
                i64::try_from(offset).map_err(|_| LiveError::State("offset exceeds i64"))?;
            let frame = encode_streamlet_payload(stream_id, signed_offset, status, &buffer[..read]);
            let record = encoder.encode_record(&frame)?;
            write_one(&record, &mut touched)?;
            offset = offset
                .checked_add(read as u64)
                .ok_or(LiveError::State("stream size overflow"))?;
        }

        let signed_end =
            i64::try_from(offset).map_err(|_| LiveError::State("final offset exceeds i64"))?;
        let eof_frame = encode_streamlet_payload(stream_id, signed_end, 0, &[]);
        let eof_record = encoder.encode_record(&eof_frame)?;
        write_one(&eof_record, &mut touched)?;

        for (idx, used) in touched.into_iter().enumerate() {
            if used {
                let mut sock = writers[idx]
                    .lock()
                    .map_err(|_| LiveError::State("express socket lock poisoned"))?;
                sock.flush()?;
            }
        }
        Ok(offset)
    }
}

impl Drop for ExpressDataServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        if let Ok(mut guard) = self.state.lock() {
            guard.cleanup_all();
        }
    }
}

fn accept_loop(
    listener: &TcpListener,
    decoder: &PayloadDecoder,
    state: &Arc<Mutex<ServerState>>,
    stop: &Arc<AtomicBool>,
) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                let worker_decoder = decoder.clone();
                let worker_state = Arc::clone(state);
                let worker_stop = Arc::clone(stop);
                workers.push(thread::spawn(move || {
                    connection_worker(stream, &worker_decoder, &worker_state, &worker_stop);
                }));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL);
            }
            Err(_) => break,
        }
    }
    for worker in workers {
        let _ = worker.join();
    }
}

fn connection_worker(
    stream: TcpStream,
    decoder: &PayloadDecoder,
    state: &Arc<Mutex<ServerState>>,
    stop: &Arc<AtomicBool>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let writer_id = stream.try_clone().ok().and_then(|writer| {
        state
            .lock()
            .ok()
            .map(|mut guard| guard.register_writer(writer))
    });
    let mut reader = RecordReader::new(stream);
    while !stop.load(Ordering::Relaxed) {
        let record = match reader.next_record_cancellable(|| stop.load(Ordering::Relaxed)) {
            Ok(Some(record)) => record,
            Err(IngressError::Read { source, .. })
                if matches!(
                    source.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Ok(None) => break,
            Err(IngressError::Read {
                part: "header",
                source,
            }) if matches!(
                source.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::BrokenPipe
            ) =>
            {
                break;
            }
            Err(error) => {
                eprintln!("<- express TCP record read error: {error}");
                break;
            }
        };
        let plaintext = match decoder.decode(&record.payload) {
            Ok(plaintext) => plaintext,
            Err(error) => {
                eprintln!(
                    "<- express TCP decrypt error ({} bytes, hdr {:02x?}): {error}",
                    record.payload.len(),
                    record.header
                );
                continue;
            }
        };
        let streamlet = match Streamlet::decode_plaintext(&plaintext) {
            Ok(Some(streamlet)) => streamlet,
            Ok(None) => continue,
            Err(error) => {
                eprintln!(
                    "<- express TCP streamlet decode error ({} bytes, head {:02x?}): {error}",
                    plaintext.len(),
                    plaintext.get(..16)
                );
                continue;
            }
        };
        if let Ok(mut guard) = state.lock() {
            guard.accept_streamlet(&streamlet);
        }
    }
    if let Some(id) = writer_id
        && let Ok(mut guard) = state.lock()
    {
        guard.unregister_writer(id);
    }
}

/// Multi-connection TCP client sending encrypted `TlvStreamlet` records.
pub struct ExpressDataClient {
    encoder: PayloadEncoder,
    streams: Vec<TcpStream>,
    used: Vec<bool>,
    next_socket: usize,
}

impl ExpressDataClient {
    /// Connects `connections.clamp(1, 8)` TCP data sockets to `addr`.
    pub fn connect(addr: SocketAddr, key: &[u8], connections: usize) -> Result<Self, LiveError> {
        let encoder = PayloadEncoder::new(key)?;
        let count = connections.clamp(1, 8);
        let mut streams = Vec::with_capacity(count);
        for _ in 0..count {
            let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))?;
            let _ = stream.set_nodelay(true);
            stream.set_write_timeout(Some(Duration::from_secs(30)))?;
            streams.push(stream);
        }
        Ok(Self {
            encoder,
            used: vec![false; count],
            streams,
            next_socket: 0,
        })
    }

    /// Streams `reader` as encrypted `TlvStreamlet` records followed by an EOF marker.
    ///
    /// Returns the total byte count sent.
    pub fn send_stream(
        &mut self,
        stream_id: i32,
        reader: &mut impl Read,
        chunk_size: usize,
    ) -> Result<u64, LiveError> {
        self.send_stream_with_progress(stream_id, reader, chunk_size, |_, _| {})
    }

    /// Streams `reader` as encrypted `TlvStreamlet` records while periodically
    /// reporting `(sent_bytes, bytes_per_sec)` to `on_progress`.
    pub fn send_stream_with_progress(
        &mut self,
        stream_id: i32,
        reader: &mut impl Read,
        chunk_size: usize,
        mut on_progress: impl FnMut(u64, u64),
    ) -> Result<u64, LiveError> {
        let chunk_len = chunk_size.clamp(1024, MAX_CHUNK_SIZE);
        let mut buffer = vec![0_u8; chunk_len];
        let mut offset: u64 = 0;
        let mut rate_meter = RateMeter::new(Instant::now(), 0);
        let mut last_progress_at: Option<Instant> = None;

        loop {
            let read = read_full_chunk(reader, &mut buffer)?;
            if read == 0 {
                break;
            }
            let status = i32::try_from(read).map_err(|_| LiveError::State("chunk exceeds i32"))?;
            let signed_offset =
                i64::try_from(offset).map_err(|_| LiveError::State("offset exceeds i64"))?;
            let frame = encode_streamlet_payload(stream_id, signed_offset, status, &buffer[..read]);
            let record = self.encoder.encode_record(&frame)?;
            self.write_record(&record)?;
            offset = offset
                .checked_add(read as u64)
                .ok_or(LiveError::State("stream size overflow"))?;

            let now = Instant::now();
            if last_progress_at
                .is_none_or(|prev| now.duration_since(prev) >= PROGRESS_EMIT_INTERVAL)
            {
                let rate = rate_meter.record(now, offset);
                last_progress_at = Some(now);
                on_progress(offset, rate);
            }
        }

        let signed_end =
            i64::try_from(offset).map_err(|_| LiveError::State("final offset exceeds i64"))?;
        let eof_frame = encode_streamlet_payload(stream_id, signed_end, 0, &[]);
        let eof_record = self.encoder.encode_record(&eof_frame)?;
        self.write_record(&eof_record)?;

        for (index, stream) in self.streams.iter_mut().enumerate() {
            if self.used[index] {
                stream.flush()?;
            }
        }
        Ok(offset)
    }

    /// Closes all connections cleanly, sending the 6-zero-byte idle stub on
    /// unused sockets to match `ExpressDataSocket` teardown.
    pub fn close(mut self) {
        for (index, stream) in self.streams.iter_mut().enumerate() {
            if !self.used[index] {
                let _ = stream.write_all(&[0_u8; 6]);
                let _ = stream.flush();
            }
        }
    }

    fn write_record(&mut self, record: &[u8]) -> Result<(), LiveError> {
        let index = self.next_socket % self.streams.len();
        self.next_socket = self.next_socket.wrapping_add(1);
        self.used[index] = true;
        self.streams[index].write_all(record)?;
        Ok(())
    }
}

fn compute_rate_bytes_per_sec(delta_bytes: u64, elapsed: Duration) -> u64 {
    let millis = elapsed.as_millis().max(1);
    let rate = (u128::from(delta_bytes) * 1000) / millis;
    u64::try_from(rate).unwrap_or(u64::MAX)
}

fn read_full_chunk(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

fn create_temp_file(inbox_dir: &Path, stream_id: i32) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    loop {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = inbox_dir.join(format!(".mcl-part-{pid}-{stream_id}-{seq}"));
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

fn publish_stream(mut active: ActiveStream) -> io::Result<(PathBuf, u64, [u8; 32], bool)> {
    let total_bytes = active.ranges.contiguous();
    active.file.flush()?;
    active.file.sync_data()?;
    active.file.seek(SeekFrom::Start(0))?;
    let sha256 = sha256_of_reader(&mut active.file)?;
    drop(active.file);

    let result = publish_no_clobber(
        &active.temp_path,
        &active.inbox_dir,
        &active.filename,
        total_bytes,
        sha256,
    );
    if result.is_err() {
        let _ = fs::remove_file(&active.temp_path);
    }
    let (destination, reused) = result?;
    Ok((destination, total_bytes, sha256, reused))
}

fn sha256_of_reader(reader: &mut impl Read) -> io::Result<[u8; 32]> {
    let mut context = Context::new(&SHA256);
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        context.update(&buffer[..read]);
    }
    let digest = context.finish();
    let mut out = [0_u8; 32];
    out.copy_from_slice(digest.as_ref());
    Ok(out)
}

/// Sanitizes a peer-supplied filename into a single safe basename.
#[must_use]
pub fn sanitize_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .filter(|&ch| !ch.is_control() && ch != '\0')
        .collect::<String>();
    let trimmed = base.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "received-file".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn publish_no_clobber(
    temp_path: &Path,
    inbox_dir: &Path,
    filename: &str,
    bytes: u64,
    sha256: [u8; 32],
) -> io::Result<(PathBuf, bool)> {
    let (stem, ext) = split_name(filename);
    for attempt in 0_u32..10_000 {
        let candidate_name = if attempt == 0 {
            filename.to_owned()
        } else if ext.is_empty() {
            format!("{stem} ({attempt})")
        } else {
            format!("{stem} ({attempt}).{ext}")
        };
        let candidate = inbox_dir.join(candidate_name);
        match fs::hard_link(temp_path, &candidate) {
            Ok(()) => {
                let _ = fs::remove_file(temp_path);
                return Ok((candidate, false));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // A retry may match the original name or an earlier numbered copy.
                // Compare only readable regular files and never overwrite a collision.
                let matches = fs::symlink_metadata(&candidate)
                    .ok()
                    .filter(|meta| meta.is_file() && meta.len() == bytes)
                    .and_then(|_| File::open(&candidate).ok())
                    .and_then(|mut file| sha256_of_reader(&mut file).ok())
                    .is_some_and(|digest| digest == sha256);
                if matches {
                    fs::remove_file(temp_path)?;
                    return Ok((candidate, true));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique output filename",
    ))
}

fn split_name(filename: &str) -> (&str, &str) {
    if let Some((stem, ext)) = filename.rsplit_once('.')
        && !stem.is_empty()
    {
        return (stem, ext);
    }
    (filename, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mcl-express-live-{}-{}-{seq}",
            label,
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sanitizes_hostile_filenames() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("C:\\Users\\a\\pic.jpg"), "pic.jpg");
        assert_eq!(sanitize_filename(".."), "received-file");
        assert_eq!(sanitize_filename("\0\r\n"), "received-file");
        assert_eq!(sanitize_filename("照片 01.heic"), "照片 01.heic");
    }

    #[test]
    fn cancelling_a_retry_removes_its_temporary_file() {
        let dir = temp_dir("cancel-retry");
        let key = generate_transfer_key().unwrap();
        let server = ExpressDataServer::start("127.0.0.1:0", &key, dir.clone()).unwrap();

        server.start_receive(42, "retry.pdf").unwrap();
        assert!(server.cancel_receive(42));
        assert!(!server.cancel_receive(42));

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        assert_eq!(leftovers.len(), 0);
    }

    #[test]
    fn multi_connection_round_trip_preserves_sha256_and_never_clobbers() {
        let dir = temp_dir("roundtrip");
        let key = generate_transfer_key().unwrap();
        let server = ExpressDataServer::start("127.0.0.1:0", &key, dir.clone()).unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{}", server.port()).parse().unwrap();

        let payload: Vec<u8> = (0..(150 * 1024))
            .map(|i| u8::try_from((i * 31 + 7) % 251).unwrap())
            .collect();
        let expected_sha = sha256_of_reader(&mut payload.as_slice()).unwrap();

        let mut client = ExpressDataClient::connect(addr, &key, 4).unwrap();

        let recv_terminal = |srv: &ExpressDataServer| loop {
            match srv.recv_event_timeout(Duration::from_secs(5)).unwrap() {
                StreamEvent::Progress { .. } => {}
                other => return other,
            }
        };

        // First transfer
        server.start_receive(1, "report.bin").unwrap();
        let sent = client
            .send_stream(1, &mut payload.as_slice(), 16 * 1024)
            .unwrap();
        assert_eq!(sent, payload.len() as u64);

        let event1 = recv_terminal(&server);
        match event1 {
            StreamEvent::Completed {
                stream_id,
                path,
                bytes,
                sha256,
                reused,
            } => {
                assert!(!reused);
                assert_eq!(stream_id, 1);
                assert_eq!(path, dir.join("report.bin"));
                assert_eq!(bytes, payload.len() as u64);
                assert_eq!(sha256, expected_sha);
                assert_eq!(fs::read(&path).unwrap(), payload);
            }
            StreamEvent::Failed { error, .. } => panic!("unexpected failure: {error}"),
            StreamEvent::Progress { .. } => unreachable!(),
        }

        // Resending identical contents reuses the original path.
        server.start_receive(2, "../dir/report.bin").unwrap();
        let sent2 = client
            .send_stream(2, &mut payload.as_slice(), 32 * 1024)
            .unwrap();
        assert_eq!(sent2, payload.len() as u64);

        let event2 = recv_terminal(&server);
        match event2 {
            StreamEvent::Completed {
                stream_id,
                path,
                bytes,
                sha256,
                reused,
            } => {
                assert!(reused);
                assert_eq!(stream_id, 2);
                assert_eq!(path, dir.join("report.bin"));
                assert_eq!(bytes, payload.len() as u64);
                assert_eq!(sha256, expected_sha);
            }
            StreamEvent::Failed { error, .. } => panic!("unexpected failure: {error}"),
            StreamEvent::Progress { .. } => unreachable!(),
        }

        assert!(!dir.join("report (1).bin").exists());

        // Equal-sized files with the same name but different contents must coexist.
        let mut changed = payload.clone();
        changed[0] ^= 1;
        for id in [4, 5] {
            server.start_receive(id, "report.bin").unwrap();
            client
                .send_stream(id, &mut changed.as_slice(), 32 * 1024)
                .unwrap();
            let event = recv_terminal(&server);
            assert!(matches!(
                event,
                StreamEvent::Completed { path, .. } if path == dir.join("report (1).bin")
            ));
        }
        assert_eq!(fs::read(dir.join("report.bin")).unwrap(), payload);
        assert_eq!(fs::read(dir.join("report (1).bin")).unwrap(), changed);
        assert!(!dir.join("report (2).bin").exists());

        // Empty (0-byte) file transfer
        server.start_receive(3, "empty.txt").unwrap();
        assert_eq!(client.send_stream(3, &mut &[][..], 4096).unwrap(), 0);
        let event3 = recv_terminal(&server);
        assert!(matches!(
            event3,
            StreamEvent::Completed {
                stream_id: 3,
                bytes: 0,
                ..
            }
        ));

        client.close();
        drop(server);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn server_sends_stream_over_accepted_tcp_socket_to_client() {
        let dir = temp_dir("server-send");
        let key = generate_transfer_key().unwrap();
        let server = ExpressDataServer::start("127.0.0.1:0", &key, dir.clone()).unwrap();
        let addr: SocketAddr = format!("127.0.0.1:{}", server.port()).parse().unwrap();

        let client = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        for _ in 0..100 {
            if server.connected_peer_count() >= 1 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(server.connected_peer_count(), 1);

        let payload: Vec<u8> = (0..(96 * 1024))
            .map(|i| u8::try_from((i * 17 + 3) % 251).unwrap())
            .collect();
        let sender = server.sender_handle();
        let payload_copy = payload.clone();
        let send_thread = thread::spawn(move || {
            sender
                .send_stream(7, &mut payload_copy.as_slice(), 16 * 1024)
                .unwrap()
        });

        let decoder = PayloadDecoder::new(&key).unwrap();
        let mut reader = RecordReader::new(client);
        let mut assembled = vec![0_u8; payload.len()];
        let mut eof_offset = None;
        while let Some(record) = reader.next_record().unwrap() {
            let plaintext = decoder.decode(&record.payload).unwrap();
            let streamlet = Streamlet::decode_plaintext(&plaintext).unwrap().unwrap();
            assert_eq!(streamlet.id, 7);
            if streamlet.status == 0 {
                eof_offset = Some(streamlet.offset);
                break;
            }
            let start = usize::try_from(streamlet.offset).unwrap();
            let end = start + streamlet.bytes.len();
            assembled[start..end].copy_from_slice(streamlet.bytes);
        }

        let sent = send_thread.join().unwrap();
        assert_eq!(sent, payload.len() as u64);
        assert_eq!(eof_offset, Some(payload.len() as u64));
        assert_eq!(assembled, payload);

        drop(server);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn set_inbox_dir_redirects_subsequent_streams() {
        let first = temp_dir("inbox-first");
        let second = temp_dir("inbox-second");
        let key = generate_transfer_key().unwrap();
        let mut server = ExpressDataServer::start("127.0.0.1:0", &key, first.clone()).unwrap();
        server.set_inbox_dir(second.clone());
        server.start_receive(42, "moved.bin").unwrap();

        let entries: Vec<_> = fs::read_dir(&second).unwrap().collect();
        assert_eq!(entries.len(), 1, "staging file must live in updated inbox");
        assert!(fs::read_dir(&first).unwrap().next().is_none());

        drop(server);
        fs::remove_dir_all(first).unwrap();
        fs::remove_dir_all(second).unwrap();
    }

    #[test]
    fn drop_stops_promptly_with_an_idle_tcp_connection() {
        let dir = temp_dir("drop-idle");
        let key = generate_transfer_key().unwrap();
        let server = ExpressDataServer::start("127.0.0.1:0", &key, dir.clone()).unwrap();
        let addr = SocketAddr::from(([127, 0, 0, 1], server.port()));
        let _idle_peer = TcpStream::connect(addr).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while server.connected_peer_count() == 0 && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(server.connected_peer_count(), 1);

        let started = std::time::Instant::now();
        drop(server);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "ExpressDataServer::drop waited {:?} with an idle connection",
            started.elapsed()
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rate_meter_smooths_bursty_parallel_chunks_without_2x_spikes() {
        let base = Instant::now();
        let mut meter = RateMeter::new(base, 0);
        // Simulate 20 MB/s steady average delivered as bursty 2 MiB chunks
        // across 8 parallel TCP connections: alternating quiet ticks (0 B) and
        // burst ticks (7.2 MB in 180 ms -> 40 MB/s raw instantaneous rate).
        let mut total: u64 = 0;
        let mut max_after_warmup: u64 = 0;
        let mut min_after_warmup: u64 = u64::MAX;
        for tick in 1..=30_u64 {
            let now = base + Duration::from_millis(tick * 180);
            if tick % 2 == 0 {
                total += 7_200_000;
            }
            let rate = meter.record(now, total);
            if tick >= 10 {
                max_after_warmup = max_after_warmup.max(rate);
                min_after_warmup = min_after_warmup.min(rate);
            }
        }
        assert!(
            max_after_warmup <= 23_500_000 && min_after_warmup >= 17_000_000,
            "expected smoothed rate near 20 MB/s, got range {min_after_warmup}..={max_after_warmup}"
        );
    }

    #[test]
    fn rate_meter_suppresses_sub_250ms_and_prebuffered_spikes() {
        let base = Instant::now();
        let mut meter = RateMeter::new(base, 0);
        // Pre-buffered pending bytes reset the baseline instead of dividing by ~1ms.
        meter.reset_baseline(base, 6 * 1024 * 1024);
        assert_eq!(
            meter.record(base + Duration::from_millis(100), 8 * 1024 * 1024),
            0
        );
        let after_half_sec = meter.record(base + Duration::from_millis(500), 16 * 1024 * 1024);
        // 10 MiB over 500 ms == 20 MiB/s (~20_971_520 B/s), NOT 16 MiB / 0.5s.
        assert!(
            (20_000_000..=22_000_000).contains(&after_half_sec),
            "unexpected rate after baseline reset: {after_half_sec}"
        );
    }
}
