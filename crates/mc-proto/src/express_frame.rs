//! Plaintext Express TLV frames from the macOS `miexpress` serializer.
//!
//! Each node carries a big-endian type (u16), tag (u16), and value length
//! (u32), followed by exactly that many bytes. An Express frame is a one-of
//! node (type 0x0101, tag 0xffff). Its value begins with a u16 selector and
//! contains the selected node when there is a value for that selector.

/// A serialized node without interpretation of its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Node<'a> {
    /// Numeric TLV type.
    pub kind: u16,
    /// Tag within the enclosing node.
    pub tag: u16,
    /// Bytes covered by the node's length field.
    pub value: &'a [u8],
}

const HEADER_LEN: usize = 8;
/// TLV type for signed 8-bit integer (`int8_t`).
pub const TYPE_I8: u16 = 1;
/// TLV type for unsigned 16-bit integer (`uint16_t`).
pub const TYPE_U16: u16 = 2;
/// TLV type for signed 32-bit integer (`int32_t`).
pub const TYPE_I32: u16 = 3;
/// TLV type for signed 64-bit integer (`int64_t`).
pub const TYPE_I64: u16 = 4;
/// TLV type for byte string (`std::string`).
pub const TYPE_BYTES: u16 = 5;
/// TLV type for a group of child nodes (`TlvNodes`).
pub const GROUP: u16 = 0x0100;
/// TLV type for a one-of root node (`TlvOneOfNodes`).
pub const ONE_OF: u16 = 0x0101;
/// Tag of the root one-of node.
pub const ROOT: u16 = 0xffff;

/// Express selector for `TlvHandshake`.
pub const SELECTOR_HANDSHAKE: u16 = 1;
/// Express selector for `TlvByteStream`.
pub const SELECTOR_BYTE_STREAM: u16 = 2;
/// Express selector for `TlvStreamSnd`.
pub const SELECTOR_STREAM_SND: u16 = 3;
/// Express selector for `TlvStreamRcvBegin`.
pub const SELECTOR_STREAM_RCV_BEGIN: u16 = 4;
/// Express selector for `TlvStreamRcvEnd`.
pub const SELECTOR_STREAM_RCV_END: u16 = 5;
/// Express selector for `TlvStreamlet`.
pub const SELECTOR_STREAMLET: u16 = 256;

/// Maximum byte-stream chunk size used by `miexpress` (`0xf000`).
pub const BYTE_STREAM_CHUNK_LEN: usize = 61_440;

/// Failure parsing a plaintext Express frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// A header, selector or value ended before its declared length.
    #[error("truncated Express TLV data")]
    Truncated,
    /// The input starts with a node other than the Express root.
    #[error("invalid Express TLV root: type {kind:#06x}, tag {tag:#06x}")]
    Root {
        /// Observed type.
        kind: u16,
        /// Observed tag.
        tag: u16,
    },
    /// Bytes remain after the declared node.
    #[error("unexpected data after the Express TLV node")]
    Trailing,
    /// The selected node tag differs from the selector in the root value.
    #[error("Express frame selector {selector} does not match node tag {tag}")]
    Selector {
        /// Selector in the root.
        selector: u16,
        /// Tag of the selected node.
        tag: u16,
    },
    /// Required typed fields were missing or had unexpected TLV types.
    #[error("invalid Express TLV field layout")]
    InvalidFields,
}

impl<'a> Node<'a> {
    fn split(bytes: &'a [u8]) -> Result<(Self, &'a [u8]), FrameError> {
        let (header, bytes) = bytes
            .split_at_checked(HEADER_LEN)
            .ok_or(FrameError::Truncated)?;
        let kind = u16::from_be_bytes([header[0], header[1]]);
        let tag = u16::from_be_bytes([header[2], header[3]]);
        let length =
            u32::from_be_bytes(header[4..8].try_into().expect("four length bytes")) as usize;
        let (value, remainder) = bytes
            .split_at_checked(length)
            .ok_or(FrameError::Truncated)?;
        Ok((Self { kind, tag, value }, remainder))
    }

    /// Iterates over a group's immediate child nodes. Other node types have
    /// no children. The iterator stops after the first parsing error.
    pub fn fields(self) -> impl Iterator<Item = Result<Self, FrameError>> {
        let mut remaining = if self.kind == GROUP { self.value } else { &[] };
        std::iter::from_fn(move || {
            if remaining.is_empty() {
                return None;
            }
            Some(match Self::split(remaining) {
                Ok((node, next)) => {
                    remaining = next;
                    Ok(node)
                }
                Err(error) => {
                    remaining = &[];
                    Err(error)
                }
            })
        })
    }

    /// Reads an `i8` from a `TYPE_I8` node.
    #[must_use]
    pub fn as_i8(self) -> Option<i8> {
        (self.kind == TYPE_I8)
            .then(|| <[u8; 1]>::try_from(self.value).ok())
            .flatten()
            .map(|[b]| i8::from_be_bytes([b]))
    }

    /// Reads a `u16` from a `TYPE_U16` node.
    #[must_use]
    pub fn as_u16(self) -> Option<u16> {
        (self.kind == TYPE_U16)
            .then(|| <[u8; 2]>::try_from(self.value).ok())
            .flatten()
            .map(u16::from_be_bytes)
    }

    /// Reads an `i32` from a `TYPE_I32` node.
    #[must_use]
    pub fn as_i32(self) -> Option<i32> {
        (self.kind == TYPE_I32)
            .then(|| <[u8; 4]>::try_from(self.value).ok())
            .flatten()
            .map(i32::from_be_bytes)
    }

    /// Reads an `i64` from a `TYPE_I64` node.
    #[must_use]
    pub fn as_i64(self) -> Option<i64> {
        (self.kind == TYPE_I64)
            .then(|| <[u8; 8]>::try_from(self.value).ok())
            .flatten()
            .map(i64::from_be_bytes)
    }

    /// Reads raw bytes from a `TYPE_BYTES` node.
    #[must_use]
    pub fn as_bytes(self) -> Option<&'a [u8]> {
        (self.kind == TYPE_BYTES).then_some(self.value)
    }

    /// Reads a nested `ONE_OF` (`0x0101`) node into `(selector, optional_child)`.
    ///
    /// An unset `TlvOneOfNodes` carries selector `0xffff` with no child node.
    #[must_use]
    pub fn as_one_of(self) -> Option<(u16, Option<Self>)> {
        if self.kind != ONE_OF {
            return None;
        }
        let (&[high, low], rest) = self.value.split_first_chunk::<2>()?;
        let selector = u16::from_be_bytes([high, low]);
        if rest.is_empty() {
            return Some((selector, None));
        }
        let (child, remainder) = Self::split(rest).ok()?;
        if child.tag != selector || !remainder.is_empty() {
            return None;
        }
        Some((selector, Some(child)))
    }
}

/// Builds the serialized children of one `TlvNodes` group and wraps it in a `TlvOneOfNodes` root.
#[derive(Debug, Default)]
pub struct GroupBuilder {
    body: Vec<u8>,
}

impl GroupBuilder {
    /// Creates an empty group builder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a raw TLV node.
    pub fn node(&mut self, kind: u16, tag: u16, value: &[u8]) -> &mut Self {
        let len = u32::try_from(value.len()).expect("TLV node fits in u32");
        self.body.extend_from_slice(&kind.to_be_bytes());
        self.body.extend_from_slice(&tag.to_be_bytes());
        self.body.extend_from_slice(&len.to_be_bytes());
        self.body.extend_from_slice(value);
        self
    }

    /// Appends a signed 8-bit integer node (`type = 1`).
    pub fn i8(&mut self, tag: u16, value: i8) -> &mut Self {
        self.node(TYPE_I8, tag, &value.to_be_bytes())
    }

    /// Appends an unsigned 16-bit integer node (`type = 2`).
    pub fn u16(&mut self, tag: u16, value: u16) -> &mut Self {
        self.node(TYPE_U16, tag, &value.to_be_bytes())
    }

    /// Appends a signed 32-bit integer node (`type = 3`).
    pub fn i32(&mut self, tag: u16, value: i32) -> &mut Self {
        self.node(TYPE_I32, tag, &value.to_be_bytes())
    }

    /// Appends a signed 64-bit integer node (`type = 4`).
    pub fn i64(&mut self, tag: u16, value: i64) -> &mut Self {
        self.node(TYPE_I64, tag, &value.to_be_bytes())
    }

    /// Appends a byte-string node (`type = 5`).
    pub fn bytes(&mut self, tag: u16, value: &[u8]) -> &mut Self {
        self.node(TYPE_BYTES, tag, value)
    }

    /// Appends a nested `ONE_OF` node (`type = 0x0101`) wrapping a `GROUP` for `selector`.
    pub fn one_of_group(&mut self, tag: u16, selector: u16, inner: &Self) -> &mut Self {
        let group_len = u32::try_from(inner.body.len()).expect("TLV group fits in u32");
        let mut value = Vec::with_capacity(2 + HEADER_LEN + inner.body.len());
        value.extend_from_slice(&selector.to_be_bytes());
        value.extend_from_slice(&GROUP.to_be_bytes());
        value.extend_from_slice(&selector.to_be_bytes());
        value.extend_from_slice(&group_len.to_be_bytes());
        value.extend_from_slice(&inner.body);
        self.node(ONE_OF, tag, &value)
    }

    /// Appends an unset nested `ONE_OF` node (`type = 0x0101`, selector `0xffff`, no child).
    pub fn empty_one_of(&mut self, tag: u16) -> &mut Self {
        self.node(ONE_OF, tag, &ROOT.to_be_bytes())
    }

    /// Wraps this group in a `OneOf` root (`0101:ffff`) with the given `selector`.
    #[must_use]
    pub fn finish_one_of(self, selector: u16) -> Vec<u8> {
        let group_len = u32::try_from(self.body.len()).expect("TLV group fits in u32");
        let root_len = u32::try_from(2 + HEADER_LEN + self.body.len()).expect("TLV root fits");
        let mut out = Vec::with_capacity(HEADER_LEN + root_len as usize);
        out.extend_from_slice(&ONE_OF.to_be_bytes());
        out.extend_from_slice(&ROOT.to_be_bytes());
        out.extend_from_slice(&root_len.to_be_bytes());
        out.extend_from_slice(&selector.to_be_bytes());
        out.extend_from_slice(&GROUP.to_be_bytes());
        out.extend_from_slice(&selector.to_be_bytes());
        out.extend_from_slice(&group_len.to_be_bytes());
        out.extend_from_slice(&self.body);
        out
    }
}

/// A plaintext Express frame received after removing any outer protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame<'a> {
    /// The selected operation. The vendor constructor uses 1 for the
    /// handshake and 3 for the stream-send descriptor.
    pub selector: u16,
    /// Group or other value associated with the selector, when present.
    pub body: Option<Node<'a>>,
}

impl<'a> Frame<'a> {
    /// Decodes one complete frame. Fields with unknown types stay opaque.
    pub fn decode(bytes: &'a [u8]) -> Result<Self, FrameError> {
        let (root, remainder) = Node::split(bytes)?;
        if (root.kind, root.tag) != (ONE_OF, ROOT) {
            return Err(FrameError::Root {
                kind: root.kind,
                tag: root.tag,
            });
        }
        if !remainder.is_empty() {
            return Err(FrameError::Trailing);
        }
        let Some((&[high, low], rest)) = root.value.split_first_chunk::<2>() else {
            return Err(FrameError::Truncated);
        };
        let selector = u16::from_be_bytes([high, low]);
        let body = if rest.is_empty() {
            None
        } else {
            let (node, remainder) = Node::split(rest)?;
            if node.tag != selector {
                return Err(FrameError::Selector {
                    selector,
                    tag: node.tag,
                });
            }
            if !remainder.is_empty() {
                return Err(FrameError::Trailing);
            }
            Some(node)
        };
        Ok(Self { selector, body })
    }
}

/// `TlvHandshake` (selector 1): server announces TCP data port and AES transfer key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handshake {
    /// Reserved / header integer (observed `0`).
    pub reserved: i32,
    /// Express protocol version (observed `1`).
    pub version: i32,
    /// Whether multi-link / data sockets are enabled (`1`).
    pub enable_multilinks: i32,
    /// TCP port listening for Express data connections.
    pub data_port: u16,
    /// Raw 16-byte AES-128-GCM transfer key for the TCP data plane.
    pub trans_key: Vec<u8>,
    /// Number of parallel TCP data connections (observed `8`).
    pub data_conns: i8,
    /// Whether to use the primary link (`0`).
    pub use_primary: i8,
}

impl Handshake {
    /// Builds the standard server handshake announcing `data_port`, `trans_key`, and `data_conns`.
    #[must_use]
    pub fn server(data_port: u16, trans_key: [u8; 16], data_conns: i8) -> Self {
        Self {
            reserved: 0,
            version: 1,
            enable_multilinks: 1,
            data_port,
            trans_key: trans_key.to_vec(),
            data_conns,
            use_primary: 0,
        }
    }

    /// Serializes as a `TlvExpressFrame` with selector `1`.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut group = GroupBuilder::new();
        group
            .i32(0, self.reserved)
            .i32(1, self.version)
            .i32(2, self.enable_multilinks)
            .i32(3, i32::from(self.data_port))
            .bytes(4, &self.trans_key)
            .i8(5, self.data_conns)
            .i8(6, self.use_primary);
        group.finish_one_of(SELECTOR_HANDSHAKE)
    }

    /// Decodes a `TlvHandshake` from a parsed `Frame`.
    pub fn decode(frame: Frame<'_>) -> Result<Self, FrameError> {
        if frame.selector != SELECTOR_HANDSHAKE {
            return Err(FrameError::InvalidFields);
        }
        let mut reserved = 0;
        let mut version = 1;
        let mut enable_multilinks = 0;
        let mut data_port = None;
        let mut trans_key = None;
        let mut data_conns = 1;
        let mut use_primary = 0;
        for field in frame.body.ok_or(FrameError::InvalidFields)?.fields() {
            let field = field?;
            match field.tag {
                0 => reserved = field.as_i32().ok_or(FrameError::InvalidFields)?,
                1 => version = field.as_i32().ok_or(FrameError::InvalidFields)?,
                2 => enable_multilinks = field.as_i32().ok_or(FrameError::InvalidFields)?,
                3 => {
                    let port = field.as_i32().ok_or(FrameError::InvalidFields)?;
                    data_port = Some(u16::try_from(port).map_err(|_| FrameError::InvalidFields)?);
                }
                4 => trans_key = Some(field.as_bytes().ok_or(FrameError::InvalidFields)?.to_vec()),
                5 => data_conns = field.as_i8().ok_or(FrameError::InvalidFields)?,
                6 => use_primary = field.as_i8().ok_or(FrameError::InvalidFields)?,
                _ => {}
            }
        }
        Ok(Self {
            reserved,
            version,
            enable_multilinks,
            data_port: data_port.ok_or(FrameError::InvalidFields)?,
            trans_key: trans_key.ok_or(FrameError::InvalidFields)?,
            data_conns,
            use_primary,
        })
    }
}

/// `TlvByteStream` (selector 2): application-level message chunk on the Express event channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByteStreamChunk {
    /// Sequence number of the logical byte-stream message.
    pub sn: i32,
    /// Chunk payload (up to 61,440 bytes).
    pub data: Vec<u8>,
    /// True on the final chunk of message `sn`.
    pub is_last: bool,
}

impl ByteStreamChunk {
    /// Serializes one chunk as a `TlvExpressFrame` with selector `2`.
    ///
    /// Wire tag 2 is `has_more` (`1` when more chunks follow, `0` on the final chunk).
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut group = GroupBuilder::new();
        group
            .i32(0, self.sn)
            .bytes(1, &self.data)
            .i8(2, i8::from(!self.is_last));
        group.finish_one_of(SELECTOR_BYTE_STREAM)
    }

    /// Splits `payload` into one or more encoded `TlvByteStream` frames for `sn`.
    #[must_use]
    pub fn encode_all(sn: i32, payload: &[u8]) -> Vec<Vec<u8>> {
        if payload.is_empty() {
            return vec![
                Self {
                    sn,
                    data: Vec::new(),
                    is_last: true,
                }
                .encode(),
            ];
        }
        let chunks: Vec<&[u8]> = payload.chunks(BYTE_STREAM_CHUNK_LEN).collect();
        let last = chunks.len() - 1;
        chunks
            .into_iter()
            .enumerate()
            .map(|(index, chunk)| {
                Self {
                    sn,
                    data: chunk.to_vec(),
                    is_last: index == last,
                }
                .encode()
            })
            .collect()
    }

    /// Decodes a `TlvByteStream` chunk from a parsed `Frame`.
    pub fn decode(frame: Frame<'_>) -> Result<Self, FrameError> {
        if frame.selector != SELECTOR_BYTE_STREAM {
            return Err(FrameError::InvalidFields);
        }
        let mut sn = None;
        let mut data = None;
        let mut is_last = None;
        for field in frame.body.ok_or(FrameError::InvalidFields)?.fields() {
            let field = field?;
            match field.tag {
                0 => sn = Some(field.as_i32().ok_or(FrameError::InvalidFields)?),
                1 => data = Some(field.as_bytes().ok_or(FrameError::InvalidFields)?.to_vec()),
                2 => is_last = Some(field.as_i8().ok_or(FrameError::InvalidFields)? == 0),
                _ => {}
            }
        }
        Ok(Self {
            sn: sn.ok_or(FrameError::InvalidFields)?,
            data: data.ok_or(FrameError::InvalidFields)?,
            is_last: is_last.ok_or(FrameError::InvalidFields)?,
        })
    }
}

/// Reassembles multi-chunk `TlvByteStream` messages (such as 516 KB `FileSendRequest`s).
#[derive(Debug, Default)]
pub struct ByteStreamReassembler {
    active_sn: Option<i32>,
    buffer: Vec<u8>,
}

impl ByteStreamReassembler {
    /// Maximum size accepted for a single control byte-stream message (16 MiB).
    pub const MAX_BYTES: usize = 16 * 1024 * 1024;

    /// Creates an empty reassembler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one chunk and returns `(sn, complete_bytes)` once `is_last` arrives.
    pub fn push(&mut self, chunk: &ByteStreamChunk) -> Result<Option<(i32, Vec<u8>)>, FrameError> {
        if self.buffer.len().saturating_add(chunk.data.len()) > Self::MAX_BYTES {
            self.active_sn = None;
            self.buffer.clear();
            return Err(FrameError::InvalidFields);
        }
        self.active_sn = Some(chunk.sn);
        self.buffer.extend_from_slice(&chunk.data);
        if chunk.is_last {
            let sn = chunk.sn;
            self.active_sn = None;
            return Ok(Some((sn, std::mem::take(&mut self.buffer))));
        }
        Ok(None)
    }
}

/// `TlvStreamSnd` (selector 3): announces an incoming file stream before TCP streamlets start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamSend {
    /// Reserved field (observed `0`).
    pub reserved: i32,
    /// Numeric stream identifier shared with `TlvStreamlet` records.
    pub stream_id: i32,
    /// Declared byte length, or `-1` when unspecified.
    pub content_length: i64,
    /// File name.
    pub filename: String,
    /// Secondary string metadata (e.g. MIME / type).
    pub mime_type: String,
    /// Optional extra metadata string.
    pub extra: String,
}

impl StreamSend {
    /// Serializes as a `TlvExpressFrame` with selector `3`.
    ///
    /// Wire tags observed on `HyperOS` / `miexpress`: tag 3 is MIME/type metadata,
    /// tag 4 is `pkt_filename`, and tag 5 is extra metadata.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut group = GroupBuilder::new();
        group
            .i32(0, self.reserved)
            .i32(1, self.stream_id)
            .i64(2, self.content_length)
            .bytes(3, self.mime_type.as_bytes())
            .bytes(4, self.filename.as_bytes())
            .bytes(5, self.extra.as_bytes());
        group.finish_one_of(SELECTOR_STREAM_SND)
    }

    /// Decodes a `TlvStreamSnd` from a parsed `Frame`.
    pub fn decode(frame: Frame<'_>) -> Result<Self, FrameError> {
        if frame.selector != SELECTOR_STREAM_SND {
            return Err(FrameError::InvalidFields);
        }
        let mut reserved = 0;
        let mut stream_id = None;
        let mut content_length = -1;
        let mut filename = String::new();
        let mut mime_type = String::new();
        let mut extra = String::new();
        for field in frame.body.ok_or(FrameError::InvalidFields)?.fields() {
            let field = field?;
            match field.tag {
                0 => reserved = field.as_i32().ok_or(FrameError::InvalidFields)?,
                1 => stream_id = Some(field.as_i32().ok_or(FrameError::InvalidFields)?),
                2 => content_length = field.as_i64().ok_or(FrameError::InvalidFields)?,
                3 => {
                    let bytes = field.as_bytes().ok_or(FrameError::InvalidFields)?;
                    mime_type = String::from_utf8_lossy(bytes).into_owned();
                }
                4 => {
                    let bytes = field.as_bytes().ok_or(FrameError::InvalidFields)?;
                    filename = String::from_utf8_lossy(bytes).into_owned();
                }
                5 => {
                    let bytes = field.as_bytes().ok_or(FrameError::InvalidFields)?;
                    extra = String::from_utf8_lossy(bytes).into_owned();
                }
                _ => {}
            }
        }
        Ok(Self {
            reserved,
            stream_id: stream_id.ok_or(FrameError::InvalidFields)?,
            content_length,
            filename,
            mime_type,
            extra,
        })
    }
}

/// `TlvStreamRcvBegin` (selector 4): receiver tells sender to start transmitting `stream_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamRcvBegin {
    /// Receiver-side control sequence number shared by all `MiExpress` replies.
    pub serial: i32,
    /// Stream identifier from `TlvStreamSnd`.
    pub stream_id: i32,
    /// Receive mode (`2` = parallel / file output as observed in logs).
    pub mode: i32,
}

impl StreamRcvBegin {
    /// Serializes as a 54-byte `TlvExpressFrame` with selector `4`.
    #[must_use]
    pub fn encode(self) -> Vec<u8> {
        let mut group = GroupBuilder::new();
        group
            .i32(0, self.serial)
            .i32(1, self.stream_id)
            .i32(2, self.mode);
        group.finish_one_of(SELECTOR_STREAM_RCV_BEGIN)
    }

    /// Decodes a `TlvStreamRcvBegin` from a parsed `Frame`.
    pub fn decode(frame: Frame<'_>) -> Result<Self, FrameError> {
        if frame.selector != SELECTOR_STREAM_RCV_BEGIN {
            return Err(FrameError::InvalidFields);
        }
        let mut serial = 0;
        let mut stream_id = None;
        let mut mode = None;
        for field in frame.body.ok_or(FrameError::InvalidFields)?.fields() {
            let field = field?;
            match field.tag {
                0 => serial = field.as_i32().ok_or(FrameError::InvalidFields)?,
                1 => stream_id = Some(field.as_i32().ok_or(FrameError::InvalidFields)?),
                2 => mode = Some(field.as_i32().ok_or(FrameError::InvalidFields)?),
                _ => {}
            }
        }
        Ok(Self {
            serial,
            stream_id: stream_id.ok_or(FrameError::InvalidFields)?,
            mode: mode.ok_or(FrameError::InvalidFields)?,
        })
    }
}

/// `TlvStreamRcvEnd` (selector 5): receiver confirms completion of `stream_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamRcvEnd {
    /// Receiver-side control sequence number shared by all `MiExpress` replies.
    pub serial: i32,
    /// Stream identifier.
    pub stream_id: i32,
    /// Result code (`1` = success as observed in logs).
    pub result: i32,
}

impl StreamRcvEnd {
    /// Serializes as a 54-byte `TlvExpressFrame` with selector `5`.
    #[must_use]
    pub fn encode(self) -> Vec<u8> {
        let mut group = GroupBuilder::new();
        group
            .i32(0, self.serial)
            .i32(1, self.stream_id)
            .i32(2, self.result);
        group.finish_one_of(SELECTOR_STREAM_RCV_END)
    }

    /// Decodes a `TlvStreamRcvEnd` from a parsed `Frame`.
    pub fn decode(frame: Frame<'_>) -> Result<Self, FrameError> {
        if frame.selector != SELECTOR_STREAM_RCV_END {
            return Err(FrameError::InvalidFields);
        }
        let mut serial = 0;
        let mut stream_id = None;
        let mut result = None;
        for field in frame.body.ok_or(FrameError::InvalidFields)?.fields() {
            let field = field?;
            match field.tag {
                0 => serial = field.as_i32().ok_or(FrameError::InvalidFields)?,
                1 => stream_id = Some(field.as_i32().ok_or(FrameError::InvalidFields)?),
                2 => result = Some(field.as_i32().ok_or(FrameError::InvalidFields)?),
                _ => {}
            }
        }
        Ok(Self {
            serial,
            stream_id: stream_id.ok_or(FrameError::InvalidFields)?,
            result: result.ok_or(FrameError::InvalidFields)?,
        })
    }
}

/// Encodes one `TlvStreamlet` (selector 256) frame with inline bytes in tag 0.
///
/// `status > 0` carries `bytes.len()`; `status == 0` marks EOF at `offset`.
#[must_use]
pub fn encode_streamlet(stream_id: i32, offset: i64, status: i32, bytes: &[u8]) -> Vec<u8> {
    let mut group = GroupBuilder::new();
    group
        .bytes(0, bytes)
        .i32(1, stream_id)
        .i64(2, offset)
        .i32(3, status);
    group.finish_one_of(SELECTOR_STREAMLET)
}

/// Encodes one `ExpressDataSocket` plaintext record in vendor zero-copy trailer format:
/// `raw_data || TlvStreamlet(tag0="") || be16(tlv_len)`.
///
/// Matches `miexpress::channel::ExpressDataSocket::EncProc` / `DecProc`, where a
/// 2 MiB chunk yields `2_097_152 + 66 + 2 = 2_097_220` plaintext bytes (+ 28B AES-GCM
/// overhead = `0x200060` wire bytes) and an EOF marker yields `68` plaintext bytes
/// (`96` wire bytes).
#[must_use]
pub fn encode_streamlet_payload(stream_id: i32, offset: i64, status: i32, bytes: &[u8]) -> Vec<u8> {
    let tlv = encode_streamlet(stream_id, offset, status, &[]);
    let tlv_len = u16::try_from(tlv.len()).expect("empty-data TlvStreamlet fits in u16");
    let mut out = Vec::with_capacity(bytes.len() + tlv.len() + 2);
    out.extend_from_slice(bytes);
    out.extend_from_slice(&tlv);
    out.extend_from_slice(&tlv_len.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Default selector 3 emitted by TlvItem::Serialize in the arm64 Mac
    // framework. The sample contains only constructor defaults.
    const STREAM_SEND: &[u8] = &[
        1, 1, 255, 255, 0, 0, 0, 74, 0, 3, 1, 0, 0, 3, 0, 0, 0, 64, 0, 3, 0, 0, 0, 0, 0, 4, 0, 0,
        0, 0, 0, 3, 0, 1, 0, 0, 0, 4, 255, 255, 255, 255, 0, 4, 0, 2, 0, 0, 0, 8, 255, 255, 255,
        255, 255, 255, 255, 255, 0, 5, 0, 3, 0, 0, 0, 0, 0, 5, 0, 4, 0, 0, 0, 0, 0, 5, 0, 5, 0, 0,
        0, 0,
    ];

    #[test]
    fn decodes_the_vendor_stream_send_descriptor() {
        let frame = Frame::decode(STREAM_SEND).unwrap();
        assert_eq!(frame.selector, 3);
        let parsed = StreamSend::decode(frame).unwrap();
        assert_eq!(parsed.stream_id, -1);
        assert_eq!(parsed.content_length, -1);
        assert_eq!(parsed.encode(), STREAM_SEND);
    }

    #[test]
    fn matches_observed_miexpress_control_frame_sizes() {
        // Observed in node_miexpress log: tag=1 sz=108
        let handshake = Handshake::server(62_848, [0x42; 16], 8);
        let raw = handshake.encode();
        assert_eq!(raw.len(), 108);
        assert_eq!(
            Handshake::decode(Frame::decode(&raw).unwrap()).unwrap(),
            handshake
        );

        // Observed: tag=2 with 6-byte payload -> sz=53; 44-byte payload -> sz=91
        let accept = ByteStreamChunk {
            sn: 0,
            data: vec![0x08, 0x02, 0x12, 0x02, 0x08, 0x01],
            is_last: true,
        };
        assert_eq!(accept.encode().len(), 53);
        let complete = ByteStreamChunk {
            sn: 0,
            data: vec![0xaa; 44],
            is_last: true,
        };
        assert_eq!(complete.encode().len(), 91);

        // Observed: tag=4 sz=54, tag=5 sz=54
        let begin = StreamRcvBegin {
            serial: 0,
            stream_id: 27,
            mode: 2,
        };
        assert_eq!(begin.encode().len(), 54);
        assert_eq!(
            StreamRcvBegin::decode(Frame::decode(&begin.encode()).unwrap()).unwrap(),
            begin
        );
        let end = StreamRcvEnd {
            serial: 0,
            stream_id: 27,
            result: 1,
        };
        assert_eq!(end.encode().len(), 54);
        assert_eq!(
            StreamRcvEnd::decode(Frame::decode(&end.encode()).unwrap()).unwrap(),
            end
        );
    }

    #[test]
    fn reassembles_multi_chunk_byte_stream() {
        let payload = vec![0x7c; 130_000];
        let frames = ByteStreamChunk::encode_all(1, &payload);
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].len(), 61_487);
        let mut reassembler = ByteStreamReassembler::new();
        let mut assembled = None;
        for raw in frames {
            let chunk = ByteStreamChunk::decode(Frame::decode(&raw).unwrap()).unwrap();
            assembled = reassembler.push(&chunk).unwrap();
        }
        assert_eq!(assembled, Some((1, payload)));
    }

    #[test]
    fn encodes_vendor_zero_copy_streamlet_payload_sizes() {
        // Observed in live Xiaomi 15 & macOS captures:
        // 2 MiB chunk -> 2_097_152 + 66 + 2 = 2_097_220 plaintext (+28B GCM = 0x200060).
        let chunk = encode_streamlet_payload(35, 0, 2 * 1024 * 1024, &vec![0xab; 2 * 1024 * 1024]);
        assert_eq!(chunk.len(), 2_097_220);
        assert_eq!(&chunk[chunk.len() - 2..], &66_u16.to_be_bytes());
        // EOF marker -> 0 + 66 + 2 = 68 plaintext (+28B GCM = 96).
        let eof = encode_streamlet_payload(35, 4_207_419, 0, &[]);
        assert_eq!(eof.len(), 68);
        assert_eq!(&eof[eof.len() - 2..], &66_u16.to_be_bytes());
    }

    #[test]
    fn checks_lengths_and_selector_before_using_the_frame() {
        assert_eq!(
            Frame::decode(&STREAM_SEND[..81]),
            Err(FrameError::Truncated)
        );
        let mut bytes = STREAM_SEND.to_vec();
        bytes[9] = 4;
        assert_eq!(
            Frame::decode(&bytes),
            Err(FrameError::Selector {
                selector: 4,
                tag: 3
            })
        );
        bytes[9] = 3;
        bytes[25] = 255;
        let mut fields = Frame::decode(&bytes).unwrap().body.unwrap().fields();
        assert_eq!(fields.next(), Some(Err(FrameError::Truncated)));
        assert_eq!(fields.next(), None);
    }
}
