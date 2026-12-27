//! `00150323` `MessageCenter` topic-protocol wire codec (`module_id = 1`).
//!
//! `HyperOS` `lyra-msg-proto` transports cross-device topic broadcasts (such as
//! `topic.name:universalClipboard` and `notifi_trans`) inside a `00150323`
//! kind-41 encrypted payload:
//!
//! ```text
//! [0]    0x01                       module_id = MODULE_ID_MESSAGE_CENTER
//! [1..]  SyncNetworkingFrame {
//!          field 1 (varint) = 4     (SYNC_FRAME_TYPE_MESSAGE_CENTER)
//!          field 8 (bytes)  = MessageCenterFrame {
//!            field 1 (bytes) = TopicProtocol
//!          }
//!        }
//! ```
//!
//! `TopicProtocol` begins with a 1-byte `protocol_flag` (`0x00` for connected
//! topic lists), followed by one or more topic records:
//!
//! * `0xff` (`HEADER_TOPIC_ID`): dynamic topic header carrying `HeaderTopicConfig`
//!   `[0x00, 0x01|0x02, topic_len, topic_name..., source_len, source..., destination_count, destinations...]`
//!   (or protobuf `MessageHeaderFrame { 1: topic_name }`).
//! * `0xfe` (`DYNAMIC_TOPIC_ID`): payload item for the immediately preceding
//!   `0xff` dynamic topic name.
//! * `0x01..=0xfd`: static topic payload item (`topic_id` from
//!   `message_center_certificate.json`, e.g. `2 = topic.name:universalClipboard`,
//!   `5 = topic.name:notify`).

use thiserror::Error;

use crate::pb::{self, Encoder, PbError};

/// `lyra-net-payload` module ID for `MessageCenter` topic broadcasts over `00150323`.
pub const MODULE_ID_MESSAGE_CENTER: u8 = 1;

/// Static topic ID assigned by `HyperOS` `lyra-msg-proto` to `topic.name:universalClipboard`.
pub const STATIC_TOPIC_ID_CLIPBOARD: u8 = 2;

/// Static topic ID assigned by `HyperOS` `lyra-msg-proto` to `topic.name:relay`.
pub const STATIC_TOPIC_ID_RELAY: u8 = 3;

/// Static topic ID assigned by `HyperOS` `lyra-msg-proto` to `topic.name:handoff`.
pub const STATIC_TOPIC_ID_HANDOFF: u8 = 4;

/// Static topic ID assigned by `HyperOS` `lyra-msg-proto` to `topic.name:notify`.
pub const STATIC_TOPIC_ID_NOTIFY: u8 = 5;

const HEADER_TOPIC_ID: u8 = 0xff;
const DYNAMIC_TOPIC_ID: u8 = 0xfe;
/// `SyncNetworkingFrame` field 1 type value for `MessageCenter` frames.
pub const SYNC_FRAME_TYPE_MESSAGE_CENTER: u64 = 4;

/// Errors returned while decoding a `MessageCenter` topic frame.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum MessageCenterError {
    /// Inner protobuf framing could not be decoded.
    #[error("message center protobuf error: {0}")]
    Protobuf(#[from] PbError),
    /// A topic item's length prefix or slice extended past the buffer.
    #[error("truncated message center topic frame")]
    Truncated,
}

/// One decoded topic item extracted from a `MessageCenter` `TopicProtocol` frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicItem {
    /// Dynamic topic name (e.g. `"notifi_trans"`, `"topic.name:universalClipboard"`),
    /// or canonical static topic name when sent using a static ID.
    pub topic_name: String,
    /// Static topic ID (`1..=0xfd`) when encoded statically, or `None` for dynamic topics.
    pub static_topic_id: Option<u8>,
    /// Low 4-bit sequence nibble (`0..=15`).
    pub seq: u8,
    /// Short `base` payload (at most 15 bytes).
    pub base: Vec<u8>,
    /// Variable-length `extend` payload.
    pub extend: Vec<u8>,
}

/// Maps a static `HyperOS` `MessageCenter` topic ID to its canonical topic name.
#[must_use]
pub fn static_topic_name(topic_id: u8) -> Option<&'static str> {
    match topic_id {
        1 => Some("topic.name:power"),
        STATIC_TOPIC_ID_CLIPBOARD => Some("topic.name:universalClipboard"),
        STATIC_TOPIC_ID_RELAY => Some("topic.name:relay"),
        STATIC_TOPIC_ID_HANDOFF => Some("topic.name:handoff"),
        STATIC_TOPIC_ID_NOTIFY => Some("topic.name:notify"),
        _ => None,
    }
}

fn encode_topic_len(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(u8::try_from(len).unwrap_or(0x7f));
    } else {
        let clamped = len.min(0x3fff);
        out.push(u8::try_from((clamped & 0x7f) | 0x80).unwrap_or(0xff));
        out.push(u8::try_from((clamped >> 7) & 0x7f).unwrap_or(0x7f));
    }
}

fn decode_topic_len(bytes: &[u8]) -> Option<(usize, usize)> {
    let first = *bytes.first()?;
    if first < 0x80 {
        Some((usize::from(first), 1))
    } else {
        let second = *bytes.get(1)?;
        let len = usize::from(first & 0x7f) | (usize::from(second & 0x7f) << 7);
        Some((len, 2))
    }
}

fn decode_header_topic_name(hdr: &[u8]) -> Option<String> {
    if hdr.len() >= 3 && hdr[0] == 0x00 && (hdr[1] == 0x01 || hdr[1] == 0x02) {
        let topic_len = usize::from(hdr[2]);
        let name = hdr.get(3..3 + topic_len)?;
        return Some(String::from_utf8_lossy(name).into_owned());
    }
    // Fallback for protobuf-encoded MessageHeaderFrame { 1: topic_name }
    pb::decode(hdr)
        .ok()
        .and_then(|fields| pb::bytes(&fields, 1).map(|b| String::from_utf8_lossy(b).into_owned()))
}

/// Encodes a dynamic-topic `MessageCenter` kind-41 payload (`module_id = 1`).
///
/// Uses `HeaderTopicConfig` (`0xff`) followed by a `DYNAMIC_TOPIC_ID` (`0xfe`)
/// payload carrying `(base, extend)`. `base` is truncated to 15 bytes and
/// `extend` to 16,383 bytes if larger than the wire encoding permits.
#[must_use]
pub fn encode_dynamic_topic(topic_name: &str, seq: u8, base: &[u8], extend: &[u8]) -> Vec<u8> {
    encode_addressed_topic(topic_name, seq, base, extend, None)
}

/// Encodes a static-topic `MessageCenter` kind-41 payload (`module_id = 1`).
///
/// Static topic IDs come from `message_center_certificate.json` (for example
/// `2 = topic.name:universalClipboard`). `HyperOS` devices also send the
/// clipboard updates in this compact form: a `protocol_flag` byte followed by
/// `[topic_id, (base_len << 4) | seq, base..., extend...]`, with no
/// `PrependHeaderTopic` (`0xff`) dynamic-topic header. `base` is truncated to
/// 15 bytes and `extend` to 16,383 bytes if larger than the wire encoding
/// permits.
///
/// `topic_id` should be a static topic ID in `1..=0xfd`.
#[must_use]
pub fn encode_static_topic(topic_id: u8, seq: u8, base: &[u8], extend: &[u8]) -> Vec<u8> {
    let seq_nibble = seq & 0x0f;
    let base_slice = &base[..base.len().min(0x0f)];
    let extend_slice = &extend[..extend.len().min(0x3fff)];

    let mut topic_protocol = Vec::with_capacity(4 + base_slice.len() + extend_slice.len());
    topic_protocol.push(0x00); // protocol_flag = 0 (connect topic list)
    topic_protocol.push(topic_id);
    let base_len_nibble = u8::try_from(base_slice.len()).unwrap_or(0x0f);
    topic_protocol.push((base_len_nibble << 4) | seq_nibble);
    topic_protocol.extend_from_slice(base_slice);
    encode_topic_len(extend_slice.len(), &mut topic_protocol);
    topic_protocol.extend_from_slice(extend_slice);
    wrap_topic_protocol(&topic_protocol)
}

/// Encodes an optional source and destination short DID for directed topics.
#[must_use]
pub fn encode_addressed_topic(
    topic_name: &str,
    seq: u8,
    base: &[u8],
    extend: &[u8],
    route: Option<(crate::did::DidShort, crate::did::DidShort)>,
) -> Vec<u8> {
    let seq_nibble = seq & 0x0f;
    let topic_bytes = topic_name.as_bytes();
    let topic_len = topic_bytes.len().min(usize::from(u8::MAX));

    // HeaderTopicConfig binary format:
    // [0x00, 0x02, topic_len, topic_name..., source_len, source..., destination_count, destinations...]
    let mut header_cfg = Vec::with_capacity(5 + topic_len);
    header_cfg.push(0x00);
    header_cfg.push(0x02);
    header_cfg.push(u8::try_from(topic_len).unwrap_or(u8::MAX));
    header_cfg.extend_from_slice(&topic_bytes[..topic_len]);
    if let Some((source, target)) = route {
        header_cfg.push(8);
        header_cfg.extend_from_slice(source.to_text().as_bytes());
        header_cfg.extend_from_slice(&[1, 8]);
        header_cfg.extend_from_slice(target.to_text().as_bytes());
    } else {
        header_cfg.extend_from_slice(&[0, 0]);
    }

    let base_slice = &base[..base.len().min(0x0f)];
    let extend_slice = &extend[..extend.len().min(0x3fff)];

    let mut topic_protocol =
        Vec::with_capacity(8 + header_cfg.len() + base_slice.len() + extend_slice.len());
    topic_protocol.push(0x00); // protocol_flag = 0 (connect topic list)
    // PrependHeaderTopic (0xff)
    topic_protocol.push(HEADER_TOPIC_ID);
    topic_protocol.push(seq_nibble);
    encode_topic_len(header_cfg.len(), &mut topic_protocol);
    topic_protocol.extend_from_slice(&header_cfg);
    // Dynamic topic item (0xfe)
    topic_protocol.push(DYNAMIC_TOPIC_ID);
    let base_len_nibble = u8::try_from(base_slice.len()).unwrap_or(0x0f);
    topic_protocol.push((base_len_nibble << 4) | seq_nibble);
    topic_protocol.extend_from_slice(base_slice);
    encode_topic_len(extend_slice.len(), &mut topic_protocol);
    topic_protocol.extend_from_slice(extend_slice);

    wrap_topic_protocol(&topic_protocol)
}

fn wrap_topic_protocol(topic_protocol: &[u8]) -> Vec<u8> {
    let mut mc_frame = Encoder::new();
    mc_frame.bytes(1, topic_protocol);

    let mut outer = Encoder::new();
    outer
        .varint(1, SYNC_FRAME_TYPE_MESSAGE_CENTER)
        .bytes(8, mc_frame.as_slice());

    let mut payload = Vec::with_capacity(1 + outer.as_slice().len());
    payload.push(MODULE_ID_MESSAGE_CENTER);
    payload.extend_from_slice(outer.as_slice());
    payload
}

/// Decodes all topic items contained in a `00150323` `MessageCenter` kind-41
/// payload (`module_id = 1`).
///
/// Returns an empty vector if `payload` is not a `MessageCenter` frame.
pub fn decode_topics(payload: &[u8]) -> Result<Vec<TopicItem>, MessageCenterError> {
    if payload.first().copied() != Some(MODULE_ID_MESSAGE_CENTER) {
        return Ok(Vec::new());
    }
    let outer = pb::decode(&payload[1..])?;
    if pb::varint(&outer, 1) != Some(SYNC_FRAME_TYPE_MESSAGE_CENTER) {
        return Ok(Vec::new());
    }
    let Some(mc_bytes) = pb::bytes(&outer, 8) else {
        return Ok(Vec::new());
    };
    let mc_frame = pb::decode(mc_bytes)?;
    let Some(topic_protocol) = pb::bytes(&mc_frame, 1) else {
        return Ok(Vec::new());
    };
    if topic_protocol.len() < 2 {
        return Ok(Vec::new());
    }

    let mut items = Vec::new();
    let mut cursor = 1_usize; // skip protocol_flag byte
    let mut current_topic = String::new();
    while cursor + 2 <= topic_protocol.len() {
        let topic_id = topic_protocol[cursor];
        let flag = topic_protocol[cursor + 1];
        cursor += 2;
        if topic_id == HEADER_TOPIC_ID {
            let (hdr_len, len_bytes) =
                decode_topic_len(&topic_protocol[cursor..]).ok_or(MessageCenterError::Truncated)?;
            cursor += len_bytes;
            let hdr_slice = topic_protocol
                .get(cursor..cursor + hdr_len)
                .ok_or(MessageCenterError::Truncated)?;
            cursor += hdr_len;
            if let Some(name) = decode_header_topic_name(hdr_slice) {
                current_topic = name;
            }
        } else if topic_id == DYNAMIC_TOPIC_ID {
            let base_len = usize::from(flag >> 4);
            let seq = flag & 0x0f;
            let base = topic_protocol
                .get(cursor..cursor + base_len)
                .ok_or(MessageCenterError::Truncated)?;
            cursor += base_len;
            let (ext_len, len_bytes) =
                decode_topic_len(&topic_protocol[cursor..]).ok_or(MessageCenterError::Truncated)?;
            cursor += len_bytes;
            let extend = topic_protocol
                .get(cursor..cursor + ext_len)
                .ok_or(MessageCenterError::Truncated)?;
            cursor += ext_len;
            items.push(TopicItem {
                topic_name: current_topic.clone(),
                static_topic_id: None,
                seq,
                base: base.to_vec(),
                extend: extend.to_vec(),
            });
        } else {
            let base_len = usize::from(flag >> 4);
            let seq = flag & 0x0f;
            let Some(base) = topic_protocol.get(cursor..cursor + base_len) else {
                break;
            };
            cursor += base_len;
            let Some((ext_len, len_bytes)) = decode_topic_len(&topic_protocol[cursor..]) else {
                break;
            };
            cursor += len_bytes;
            let Some(extend) = topic_protocol.get(cursor..cursor + ext_len) else {
                break;
            };
            cursor += ext_len;
            let topic_name = static_topic_name(topic_id)
                .map_or_else(|| format!("static:{topic_id}"), str::to_owned);
            items.push(TopicItem {
                topic_name,
                static_topic_id: Some(topic_id),
                seq,
                base: base.to_vec(),
                extend: extend.to_vec(),
            });
        }
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_topic_round_trips_short_and_long_payloads() {
        let json = r#"{"className":"noti_trans","methodName":"sub","data":{"app_list":[{"packageName":"com.tencent.mm"}]}}"#;
        let wire = encode_dynamic_topic("notifi_trans", 7, &[0x00], json.as_bytes());
        let decoded = decode_topics(&wire).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].topic_name, "notifi_trans");
        assert_eq!(decoded[0].static_topic_id, None);
        assert_eq!(decoded[0].seq, 7);
        assert_eq!(decoded[0].base, vec![0x00]);
        assert_eq!(decoded[0].extend, json.as_bytes());

        // > 127 bytes exercises the 2-byte varint length encoding.
        let big = "x".repeat(300);
        let wire_big = encode_dynamic_topic("notifi_trans", 0x15, &[0x00], big.as_bytes());
        let decoded_big = decode_topics(&wire_big).unwrap();
        assert_eq!(decoded_big.len(), 1);
        assert_eq!(decoded_big[0].seq, 5);
        assert_eq!(decoded_big[0].extend, big.as_bytes());
    }

    #[test]
    fn non_message_center_payload_returns_empty() {
        assert_eq!(decode_topics(&[0x00, 0x08, 0x01]).unwrap(), Vec::new());
    }

    #[test]
    fn static_topic_round_trips_without_a_dynamic_header() {
        let wire = encode_static_topic(STATIC_TOPIC_ID_CLIPBOARD, 0x1a, &[0x00, 236], b"hello");
        let decoded = decode_topics(&wire).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].static_topic_id, Some(STATIC_TOPIC_ID_CLIPBOARD));
        assert_eq!(decoded[0].topic_name, "topic.name:universalClipboard");
        assert_eq!(decoded[0].seq, 0x0a);
        assert_eq!(decoded[0].base, vec![0x00, 236]);
        assert_eq!(decoded[0].extend, b"hello");
    }
}
