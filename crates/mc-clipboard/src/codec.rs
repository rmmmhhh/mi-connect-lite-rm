//! Wire codecs for Xiaomi's `dist_clipboard` (`universalClipboard`) protocol.
//!
//! Verified against `dist_clipboard.framework` (`BroadcastCodec::Encode`,
//! `BroadcastCodec::Decode`, `BroadcastCodec::DecodeShortText`, and
//! `MimeMapper` table at `0x1d63b8`) and live `PublishToTopic` logs.

use mc_proto::message_center::{
    MODULE_ID_MESSAGE_CENTER as PROTO_MODULE_ID_MESSAGE_CENTER,
    STATIC_TOPIC_ID_CLIPBOARD as PROTO_STATIC_TOPIC_ID_CLIPBOARD, decode_topics,
    encode_static_topic,
};
use mc_proto::pb::{self, Encoder, PbError};

/// Lyra service name for cross-device clipboard channels.
pub const SERVICE_NAME: &str = "com.milink.service:universalClipboard";

/// Topic name used by `dist_clipboard` for short broadcast updates.
pub const TOPIC_NAME: &str = "topic.name:universalClipboard";

/// Maximum inline short-text payload size (`0xc00` = 3072 bytes) observed in
/// `BroadcastCodec::Encode`. Larger payloads set `needs_channel_pull = true`.
pub const MAX_SHORT_TEXT_BYTES: usize = 3072;

/// Default `BroadcastCodec` protocol version byte (`version = 0` observed as `0x00`).
pub const PROTOCOL_VERSION: u8 = 0;

/// MIME code for `image/bmp`.
pub const MIME_IMAGE_BMP: u8 = 151;
/// MIME code for `image/gif`.
pub const MIME_IMAGE_GIF: u8 = 152;
/// MIME code for `image/jpeg`.
pub const MIME_IMAGE_JPEG: u8 = 155;
/// MIME code for `image/png`.
pub const MIME_IMAGE_PNG: u8 = 157;
/// MIME code for `image/svg+xml`.
pub const MIME_IMAGE_SVG: u8 = 158;
/// MIME code for `image/tiff`.
pub const MIME_IMAGE_TIFF: u8 = 159;
/// MIME code for `text/html`.
pub const MIME_TEXT_HTML: u8 = 185;
/// MIME code for `text/plain`.
pub const MIME_TEXT_PLAIN: u8 = 189;
/// MIME code for `text/rtf`.
pub const MIME_TEXT_RTF: u8 = 191;
/// MIME code for `text/universal` (primary short plain text MIME).
pub const MIME_TEXT_UNIVERSAL: u8 = 236;
/// MIME code for `text/universal-html`.
pub const MIME_TEXT_UNIVERSAL_HTML: u8 = 237;
/// MIME code for `image/universal-bmp`.
pub const MIME_IMAGE_UNIVERSAL_BMP: u8 = 238;
/// MIME code for `text/universal-both-text-html` (always requires channel pull).
pub const MIME_TEXT_UNIVERSAL_BOTH: u8 = 239;
/// MIME code for `image/*`.
pub const MIME_IMAGE_ANY: u8 = 240;
/// MIME code for `image/heic`.
pub const MIME_IMAGE_HEIC: u8 = 241;
/// MIME code for `image/heif`.
pub const MIME_IMAGE_HEIF: u8 = 242;

const MIME_TABLE: &[(u8, &str)] = &[
    (MIME_IMAGE_BMP, "image/bmp"),
    (MIME_IMAGE_GIF, "image/gif"),
    (MIME_IMAGE_JPEG, "image/jpeg"),
    (MIME_IMAGE_PNG, "image/png"),
    (MIME_IMAGE_SVG, "image/svg+xml"),
    (MIME_IMAGE_TIFF, "image/tiff"),
    (MIME_TEXT_HTML, "text/html"),
    (MIME_TEXT_PLAIN, "text/plain"),
    (MIME_TEXT_RTF, "text/rtf"),
    (193, "text/text"),
    (MIME_TEXT_UNIVERSAL, "text/universal"),
    (MIME_TEXT_UNIVERSAL_HTML, "text/universal-html"),
    (MIME_IMAGE_UNIVERSAL_BMP, "image/universal-bmp"),
    (MIME_TEXT_UNIVERSAL_BOTH, "text/universal-both-text-html"),
    (MIME_IMAGE_ANY, "image/*"),
    (MIME_IMAGE_HEIC, "image/heic"),
    (MIME_IMAGE_HEIF, "image/heif"),
];

/// Maps a MIME string to its 1-byte `dist_clipboard` `MimeMapper` code.
#[must_use]
pub fn mime_to_code(mime: &str) -> Option<u8> {
    MIME_TABLE
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(mime))
        .map(|(code, _)| *code)
}

/// Maps a 1-byte `dist_clipboard` `MimeMapper` code back to its MIME string.
#[must_use]
pub fn code_to_mime(code: u8) -> Option<&'static str> {
    MIME_TABLE
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, name)| *name)
}

/// Failure encoding or decoding a clipboard broadcast or packet.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodecError {
    /// `base` buffer is empty or missing MIME codes.
    #[error("empty or truncated clipboard broadcast base header")]
    EmptyBase,
    /// Multi-item short text `extend` framing is truncated or out of bounds.
    #[error("malformed clipboard short-text extend buffer")]
    MalformedExtend,
    /// Inline short-text bytes are not valid UTF-8.
    #[error("clipboard text payload is not valid UTF-8")]
    InvalidUtf8,
    /// Broadcast requires opening the clipboard service channel to pull full data.
    #[error("clipboard item is lazy-loaded and carries no inline short text")]
    RequiresChannelPull,
    /// Protobuf framing error.
    #[error("clipboard packet protobuf error: {0}")]
    Protobuf(#[from] PbError),
}

/// Decoded `dist_clipboard` broadcast announcement (`base` + `extend`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BroadcastMessage {
    /// 7-bit sequence/version identifier (`base[0] >> 1`, `0..=127`),
    /// used by `HyperOS` `UniClip` to form `sessionId = <did>_<seq>`.
    pub version: u8,
    /// `false` (`bit 0 == 0`) when short text is carried inline in `extend`;
    /// `true` (`bit 0 == 1`) when full content must be pulled over `ClipChannel`.
    pub needs_channel_pull: bool,
    /// One-byte `MimeMapper` codes (`base[1..]`).
    pub mime_codes: Vec<u8>,
    /// Inline short-text bytes (or empty / metadata when `needs_channel_pull` is set).
    pub extend: Vec<u8>,
}

impl BroadcastMessage {
    /// Encodes a single plain-text clipboard item (`text/universal`, code 236) with `version = 0`.
    ///
    /// Texts up to [`MAX_SHORT_TEXT_BYTES`] are embedded inline in `extend`
    /// with `needs_channel_pull = false` (matching `baseSize=2, mimes=[236:text/universal]`).
    /// Longer texts set `needs_channel_pull = true` and leave `extend` empty.
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        Self::from_text_with_sequence(text, PROTOCOL_VERSION)
    }

    /// Encodes a single plain-text clipboard item (`text/universal`, code 236) carrying a
    /// 7-bit `sequence_id` (`0..=127`) in `base[0] >> 1` so successive copies avoid
    /// `UniClip` `sessionId` conflict detection.
    #[must_use]
    pub fn from_text_with_sequence(text: &str, sequence_id: u8) -> Self {
        let version = sequence_id & 0x7f;
        let bytes = text.as_bytes();
        if bytes.len() <= MAX_SHORT_TEXT_BYTES {
            Self {
                version,
                needs_channel_pull: false,
                mime_codes: vec![MIME_TEXT_UNIVERSAL],
                extend: bytes.to_vec(),
            }
        } else {
            Self {
                version,
                needs_channel_pull: true,
                mime_codes: vec![MIME_TEXT_UNIVERSAL],
                extend: Vec::new(),
            }
        }
    }

    /// Encodes multiple short text representations (e.g. plain text + HTML) using
    /// `BroadcastCodec`'s `[index_be_u32, len_be_u32, utf8]` framing when total
    /// size fits within [`MAX_SHORT_TEXT_BYTES`].
    #[must_use]
    pub fn from_multi_text(items: &[(u8, &str)]) -> Self {
        if items.len() == 1 && items[0].0 != MIME_TEXT_UNIVERSAL_BOTH {
            let (code, text) = items[0];
            let inline = text.len() <= MAX_SHORT_TEXT_BYTES;
            return Self {
                version: PROTOCOL_VERSION,
                needs_channel_pull: !inline,
                mime_codes: vec![code],
                extend: if inline {
                    text.as_bytes().to_vec()
                } else {
                    Vec::new()
                },
            };
        }

        let mime_codes: Vec<u8> = items.iter().map(|(code, _)| *code).collect();
        let has_both = mime_codes.contains(&MIME_TEXT_UNIVERSAL_BOTH);
        let total_text: usize = items.iter().map(|(_, t)| t.len()).sum();
        if has_both || items.is_empty() || total_text > MAX_SHORT_TEXT_BYTES {
            return Self {
                version: PROTOCOL_VERSION,
                needs_channel_pull: true,
                mime_codes,
                extend: Vec::new(),
            };
        }

        let mut extend = Vec::new();
        for (idx, (_, text)) in items.iter().enumerate() {
            let idx_u32 = u32::try_from(idx).unwrap_or(u32::MAX);
            let len_u32 = u32::try_from(text.len()).unwrap_or(u32::MAX);
            extend.extend_from_slice(&idx_u32.to_be_bytes());
            extend.extend_from_slice(&len_u32.to_be_bytes());
            extend.extend_from_slice(text.as_bytes());
        }
        Self {
            version: PROTOCOL_VERSION,
            needs_channel_pull: false,
            mime_codes,
            extend,
        }
    }

    /// Encodes this broadcast into `(base, extend)` byte vectors matching `BroadcastCodec::Encode`.
    #[must_use]
    pub fn encode(&self) -> (Vec<u8>, Vec<u8>) {
        let header = (self.version << 1) | u8::from(self.needs_channel_pull);
        let mut base = Vec::with_capacity(1 + self.mime_codes.len());
        base.push(header);
        base.extend_from_slice(&self.mime_codes);
        (base, self.extend.clone())
    }

    /// Decodes `(base, extend)` matching `BroadcastCodec::Decode` (`0x172310`).
    pub fn decode(base: &[u8], extend: &[u8]) -> Result<Self, CodecError> {
        let Some(&first) = base.first() else {
            return Err(CodecError::EmptyBase);
        };
        Ok(Self {
            version: first >> 1,
            needs_channel_pull: (first & 1) != 0,
            mime_codes: base[1..].to_vec(),
            extend: extend.to_vec(),
        })
    }

    /// Decodes inline short-text items matching `BroadcastCodec::DecodeShortText` (`0x1729c0`).
    pub fn decode_short_text(&self) -> Result<Vec<(u8, String)>, CodecError> {
        if self.needs_channel_pull {
            return Err(CodecError::RequiresChannelPull);
        }
        if self.mime_codes.is_empty() || self.extend.is_empty() {
            return Err(CodecError::MalformedExtend);
        }
        if self.mime_codes.len() == 1 {
            let code = self.mime_codes[0];
            if code == MIME_TEXT_UNIVERSAL_BOTH {
                return Err(CodecError::RequiresChannelPull);
            }
            let text =
                String::from_utf8(self.extend.clone()).map_err(|_| CodecError::InvalidUtf8)?;
            return Ok(vec![(code, text)]);
        }

        // Multi-MIME framing: repeated [index_be_u32, length_be_u32, utf8_bytes].
        if self.extend.len() < 8 {
            return Err(CodecError::MalformedExtend);
        }
        let first_idx = u32::from_be_bytes(self.extend[0..4].try_into().expect("4 bytes"));
        if first_idx != 0 {
            return Err(CodecError::MalformedExtend);
        }
        let mut items = Vec::new();
        let mut cursor = 0_usize;
        while cursor + 8 <= self.extend.len() {
            let idx =
                u32::from_be_bytes(self.extend[cursor..cursor + 4].try_into().expect("4 bytes"));
            let len = i32::from_be_bytes(
                self.extend[cursor + 4..cursor + 8]
                    .try_into()
                    .expect("4 bytes"),
            );
            let Ok(len) = usize::try_from(len) else {
                return Err(CodecError::MalformedExtend);
            };
            cursor += 8;
            let Some(slice) = self.extend.get(cursor..cursor + len) else {
                return Err(CodecError::MalformedExtend);
            };
            cursor += len;
            let text = std::str::from_utf8(slice)
                .map_err(|_| CodecError::InvalidUtf8)?
                .to_owned();
            let code = self
                .mime_codes
                .get(idx as usize)
                .copied()
                .unwrap_or(MIME_TEXT_UNIVERSAL);
            items.push((code, text));
        }
        if items.is_empty() {
            return Err(CodecError::MalformedExtend);
        }
        Ok(items)
    }

    /// Extracts the preferred plain text string if inline short text is present.
    pub fn preferred_text(&self) -> Result<String, CodecError> {
        let items = self.decode_short_text()?;
        if let Some((_, text)) = items
            .iter()
            .find(|(code, _)| matches!(*code, MIME_TEXT_UNIVERSAL | MIME_TEXT_PLAIN))
        {
            return Ok(text.clone());
        }
        Ok(items.into_iter().next().map_or_default(|(_, t)| t))
    }
}

/// Wire envelope for carrying a `BroadcastMessage` (or arbitrary clipboard update)
/// over a Lyra `com.milink.service:universalClipboard` channel packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipPacket {
    /// Monotonic sequence number for deduplication.
    pub sequence: u64,
    /// Sender short device ID (e.g. `"0F1E2D3C"`).
    pub source_did: String,
    /// `BroadcastCodec` `base` bytes.
    pub base: Vec<u8>,
    /// `BroadcastCodec` `extend` bytes (or full UTF-8 text when `full_text` is empty).
    pub extend: Vec<u8>,
    /// Optional full UTF-8 text for payloads exceeding `MAX_SHORT_TEXT_BYTES`.
    pub full_text: Option<String>,
}

impl ClipPacket {
    /// Decodes the plain-text clipboard content carried by this packet.
    ///
    /// Long updates keep their text in `full_text`; inline short updates decode
    /// it from the `BroadcastCodec` payload. Returns `None` when the packet only
    /// announces a channel pull or cannot be decoded.
    #[must_use]
    pub fn plain_text(&self) -> Option<String> {
        if let Some(text) = &self.full_text {
            return Some(text.clone());
        }
        BroadcastMessage::decode(&self.base, &self.extend)
            .ok()?
            .preferred_text()
            .ok()
    }

    /// Encodes this clipboard packet as compact protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        enc.varint(1, self.sequence);
        if !self.source_did.is_empty() {
            enc.text(2, &self.source_did);
        }
        if !self.base.is_empty() {
            enc.bytes(3, &self.base);
        }
        if !self.extend.is_empty() {
            enc.bytes(4, &self.extend);
        }
        if let Some(full) = &self.full_text {
            enc.text(5, full);
        }
        enc.into_vec()
    }

    /// Decodes a clipboard packet from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, CodecError> {
        let fields = pb::decode(bytes)?;
        let sequence = pb::varint(&fields, 1).unwrap_or(0);
        let source_did =
            pb::bytes(&fields, 2).map_or_default(|b| String::from_utf8_lossy(b).into_owned());
        let base = pb::bytes(&fields, 3).unwrap_or_default().to_vec();
        let extend = pb::bytes(&fields, 4).unwrap_or_default().to_vec();
        let full_text = pb::bytes(&fields, 5)
            .map(|b| std::str::from_utf8(b).map(str::to_owned))
            .transpose()
            .map_err(|_| CodecError::InvalidUtf8)?;
        Ok(Self {
            sequence,
            source_did,
            base,
            extend,
            full_text,
        })
    }
}

/// `lyra-net-payload` module ID for `MessageCenter` topic broadcasts over `00150323`.
pub const MODULE_ID_MESSAGE_CENTER: u8 = PROTO_MODULE_ID_MESSAGE_CENTER;

/// Static topic ID assigned by `HyperOS` `lyra-msg-proto` to `topic.name:universalClipboard`.
pub const STATIC_TOPIC_ID_CLIPBOARD: u8 = PROTO_STATIC_TOPIC_ID_CLIPBOARD;

/// Encodes a [`BroadcastMessage`] as a `00150323` `MessageCenter` kind-41 payload
/// (`module_id = 1` + `SyncNetworkingFrame { 1: 4, 8: MessageCenterFrame { 1: TopicProtocol } }`)
/// carrying `topic.name:universalClipboard`.
#[must_use]
pub fn encode_message_center_clipboard(seq: u8, msg: &BroadcastMessage) -> Vec<u8> {
    let (base, extend) = msg.encode();
    // Match the phone's own `universalClipboard` broadcast, which uses the
    // static topic ID 2 rather than a dynamic `0xff` topic header. Older
    // HyperOS builds can subscribe only to the static ID, so the dynamic form
    // was accepted by newer phones but silently ignored by them.
    encode_static_topic(STATIC_TOPIC_ID_CLIPBOARD, seq, &base, &extend)
}

/// Decodes a `00150323` `MessageCenter` kind-41 payload (`module_id = 1`) and returns
/// `(seq_nibble, BroadcastMessage)` when it contains a `topic.name:universalClipboard` item.
pub fn decode_message_center_clipboard(
    payload: &[u8],
) -> Result<Option<(u8, BroadcastMessage)>, CodecError> {
    let items = decode_topics(payload).map_err(|_| CodecError::MalformedExtend)?;
    for item in items {
        if item.static_topic_id == Some(STATIC_TOPIC_ID_CLIPBOARD) || item.topic_name == TOPIC_NAME
        {
            return Ok(Some((
                item.seq,
                BroadcastMessage::decode(&item.base, &item.extend)?,
            )));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_mapper_matches_dist_clipboard_codes() {
        assert_eq!(mime_to_code("text/universal"), Some(236));
        assert_eq!(mime_to_code("text/universal-html"), Some(237));
        assert_eq!(mime_to_code("image/universal-bmp"), Some(238));
        assert_eq!(mime_to_code("text/universal-both-text-html"), Some(239));
        assert_eq!(mime_to_code("image/jpeg"), Some(155));
        assert_eq!(mime_to_code("image/png"), Some(157));
        assert_eq!(code_to_mime(236), Some("text/universal"));
        assert_eq!(code_to_mime(189), Some("text/plain"));
    }

    #[test]
    fn short_text_broadcast_matches_observed_two_byte_base() {
        // Matches real log: baseSize=2, extendSize=14, mimes=[236:text/universal]
        let msg = BroadcastMessage::from_text("hello xiaomi16");
        let (base, extend) = msg.encode();
        assert_eq!(base, vec![0x00, 236]);
        assert_eq!(extend.len(), 14);

        let decoded = BroadcastMessage::decode(&base, &extend).unwrap();
        assert_eq!(decoded.version, 0);
        assert!(!decoded.needs_channel_pull);
        assert_eq!(decoded.mime_codes, vec![236]);
        assert_eq!(decoded.preferred_text().unwrap(), "hello xiaomi16");
    }

    #[test]
    fn oversized_text_sets_channel_pull_bit() {
        let big = "a".repeat(MAX_SHORT_TEXT_BYTES + 1);
        let msg = BroadcastMessage::from_text(&big);
        let (base, extend) = msg.encode();
        assert_eq!(base, vec![0x01, 236]);
        assert_eq!(extend, []);

        let decoded = BroadcastMessage::decode(&base, &extend).unwrap();
        assert!(decoded.needs_channel_pull);
        assert_eq!(
            decoded.decode_short_text(),
            Err(CodecError::RequiresChannelPull)
        );
    }

    #[test]
    fn multi_mime_short_text_round_trips() {
        let msg = BroadcastMessage::from_multi_text(&[
            (MIME_TEXT_UNIVERSAL, "hi"),
            (MIME_TEXT_UNIVERSAL_HTML, "<b>hi</b>"),
        ]);
        let (base, extend) = msg.encode();
        assert_eq!(base, vec![0x00, 236, 237]);
        let decoded = BroadcastMessage::decode(&base, &extend).unwrap();
        let items = decoded.decode_short_text().unwrap();
        assert_eq!(
            items,
            vec![
                (MIME_TEXT_UNIVERSAL, "hi".to_owned()),
                (MIME_TEXT_UNIVERSAL_HTML, "<b>hi</b>".to_owned()),
            ]
        );
        assert_eq!(decoded.preferred_text().unwrap(), "hi");
    }

    #[test]
    fn clip_packet_round_trips() {
        let msg = BroadcastMessage::from_text("同步剪贴板测试");
        let (base, extend) = msg.encode();
        let pkt = ClipPacket {
            sequence: 42,
            source_did: "0F1E2D3C".to_owned(),
            base,
            extend,
            full_text: None,
        };
        let wire = pkt.encode();
        assert_eq!(ClipPacket::decode(&wire).unwrap(), pkt);
    }

    #[test]
    fn clip_packet_exposes_plain_text_for_inline_and_full_text_updates() {
        let msg = BroadcastMessage::from_text("inline preview");
        let (base, extend) = msg.encode();
        let inline = ClipPacket {
            sequence: 1,
            source_did: String::new(),
            base,
            extend,
            full_text: None,
        };
        assert_eq!(inline.plain_text().as_deref(), Some("inline preview"));

        let full = ClipPacket {
            sequence: 2,
            source_did: String::new(),
            base: vec![0x01, MIME_TEXT_UNIVERSAL],
            extend: Vec::new(),
            full_text: Some("长文本".to_owned()),
        };
        assert_eq!(full.plain_text().as_deref(), Some("长文本"));

        // A pull-only announcement without `full_text` has no local text to show.
        let pull_only = ClipPacket {
            full_text: None,
            ..full
        };
        assert_eq!(pull_only.plain_text(), None);
    }

    #[test]
    fn message_center_clipboard_round_trips_short_and_long_inline_text() {
        for text in ["hello xiaomi 15", &"中".repeat(100)] {
            let msg = BroadcastMessage::from_text(text);
            let wire = encode_message_center_clipboard(5, &msg);
            assert_eq!(wire[0], MODULE_ID_MESSAGE_CENTER);
            let items = decode_topics(&wire).expect("message center topics");
            assert_eq!(items.len(), 1);
            assert_eq!(
                items[0].static_topic_id,
                Some(STATIC_TOPIC_ID_CLIPBOARD),
                "clipboard sends use the same static topic ID 2 as the phone"
            );
            assert_eq!(items[0].seq, 5);
            let (seq, decoded) = decode_message_center_clipboard(&wire)
                .expect("decodes")
                .expect("clipboard topic");
            assert_eq!(seq, 5);
            assert_eq!(decoded, msg);
            assert_eq!(decoded.preferred_text().unwrap(), text);
        }
    }

    #[test]
    fn clipboard_topic_and_broadcast_use_the_same_sequence() {
        let msg = BroadcastMessage::from_text_with_sequence("same sequence", 0x29);
        let wire = encode_message_center_clipboard(msg.version & 0x0f, &msg);
        let items = decode_topics(&wire).unwrap();
        assert_eq!(items[0].seq, 0x09);
        let decoded = BroadcastMessage::decode(&items[0].base, &items[0].extend).unwrap();
        assert_eq!(decoded.version, 0x29);
        assert_eq!(decoded.version & 0x0f, items[0].seq);
    }

    fn wrap_message_center_topic_protocol(topic_protocol: &[u8]) -> Vec<u8> {
        let mut mc_frame = Encoder::new();
        mc_frame.bytes(1, topic_protocol);

        let mut outer = Encoder::new();
        outer
            .varint(1, mc_proto::message_center::SYNC_FRAME_TYPE_MESSAGE_CENTER)
            .bytes(8, mc_frame.as_slice());

        let mut payload = Vec::with_capacity(1 + outer.as_slice().len());
        payload.push(MODULE_ID_MESSAGE_CENTER);
        payload.extend_from_slice(outer.as_slice());
        payload
    }

    #[test]
    fn decodes_hyperos_static_topic_id_2_clipboard() {
        // Matches observed Xiaomi 16 log:
        // static_dynamic=1, topic_name=topic.name:universalClipboard, topic_id=2,
        // seq=13, flag=45 (0x2d => base_len=2, seq=13), base=[100, 236], extend="123456"
        let topic_protocol = vec![
            0x00,
            STATIC_TOPIC_ID_CLIPBOARD,
            (2 << 4) | 0x0d,
            100,
            MIME_TEXT_UNIVERSAL,
            6,
            b'1',
            b'2',
            b'3',
            b'4',
            b'5',
            b'6',
        ];
        let payload = wrap_message_center_topic_protocol(&topic_protocol);
        assert_eq!(payload.len(), 19);
        let (seq, msg) = decode_message_center_clipboard(&payload)
            .expect("decodes")
            .expect("static topic 2");
        assert_eq!(seq, 13);
        assert_eq!(msg.version, 50);
        assert!(!msg.needs_channel_pull);
        assert_eq!(msg.preferred_text().unwrap(), "123456");
    }

    #[test]
    fn decodes_static_topic_id_2_after_other_static_topic() {
        let topic_protocol = vec![
            0x00,
            1, // another static topic item before topic_id=2
            (2 << 4) | 1,
            0xaa,
            0xbb,
            3,
            0x01,
            0x02,
            0x03,
            STATIC_TOPIC_ID_CLIPBOARD,
            (2 << 4) | 4,
            0x02, // sequence_id = 1
            MIME_TEXT_UNIVERSAL,
            5,
            b'h',
            b'e',
            b'l',
            b'l',
            b'o',
        ];
        let payload = wrap_message_center_topic_protocol(&topic_protocol);
        let (seq, msg) = decode_message_center_clipboard(&payload)
            .expect("decodes")
            .expect("static topic 2 after other static item");
        assert_eq!(seq, 4);
        assert_eq!(msg.version, 1);
        assert_eq!(msg.preferred_text().unwrap(), "hello");
    }
}
