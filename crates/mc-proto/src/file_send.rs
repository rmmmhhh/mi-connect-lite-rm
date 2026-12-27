//! `FileSendProtocol` protobuf messages exchanged over `miLyraShareTransfer`
//! `ExpressChannel` byte streams (`TlvByteStream`, selector 2).
//!
//! Field numbers and message types are derived from `FileSendProtocol`,
//! `FileSendRequest`, `FileSendRequestResponse`, `FileSendComplete`, and
//! `FileSendCompleteResponse` in `HyperConnectSDK`.

use crate::pb::{self, Encoder, PbError};

/// Message type for `FileSendRequest`.
pub const TYPE_SEND_REQUEST: u32 = 1;
/// Message type for `FileSendRequestResponse`.
pub const TYPE_SEND_REQUEST_RESPONSE: u32 = 2;
/// Message type for `FileSendCancel`.
pub const TYPE_SEND_CANCEL: u32 = 3;
/// Message type for `FileSendCancelResponse`.
pub const TYPE_SEND_CANCEL_RESPONSE: u32 = 4;
/// Message type for `FileSendComplete`.
pub const TYPE_SEND_COMPLETE: u32 = 7;
/// Message type for `FileSendCompleteResponse`.
pub const TYPE_SEND_COMPLETE_RESPONSE: u32 = 8;

/// Outer `FileSendProtocol` wrapper message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSendProtocol {
    /// Operation code (`1` = request, `2` = request response, `7` = complete, `8` = complete response).
    pub msg_type: u32,
    /// Serialized inner protobuf payload.
    pub data: Vec<u8>,
    /// Outer envelope version (field 3).
    pub version: u32,
}

impl FileSendProtocol {
    /// Encodes the outer `FileSendProtocol` message.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        if self.msg_type != 0 {
            enc.varint(1, u64::from(self.msg_type));
        }
        if !self.data.is_empty() {
            enc.bytes(2, &self.data);
        }
        if self.version != 0 {
            enc.varint(3, u64::from(self.version));
        }
        enc.into_vec()
    }

    /// Decodes an outer `FileSendProtocol` message.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = pb::decode(bytes)?;
        let msg_type = pb::varint(&fields, 1)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let data = pb::bytes(&fields, 2).unwrap_or_default().to_vec();
        let version = pb::varint(&fields, 3)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        Ok(Self {
            msg_type,
            data,
            version,
        })
    }
}

/// One file entry inside `FileSendRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileInfo {
    /// Display file name (field 1).
    pub name: String,
    /// File size in bytes (field 2).
    pub size: u64,
    /// Per-file identifier (field 3).
    pub id: String,
    /// Optional file hash (field 4).
    pub hash: String,
    /// MIME type (field 5).
    pub mime_type: String,
}

impl FileInfo {
    /// Encodes one `FileSendRequest.FileInfo` message.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        if !self.name.is_empty() {
            enc.text(1, &self.name);
        }
        if self.size != 0 {
            enc.varint(2, self.size);
        }
        if !self.id.is_empty() {
            enc.text(3, &self.id);
        }
        if !self.hash.is_empty() {
            enc.text(4, &self.hash);
        }
        if !self.mime_type.is_empty() {
            enc.text(5, &self.mime_type);
        }
        enc.into_vec()
    }

    /// Decodes one `FileSendRequest.FileInfo` message.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = pb::decode(bytes)?;
        Ok(Self {
            name: text_field(&fields, 1),
            size: pb::varint(&fields, 2).unwrap_or(0),
            id: text_field(&fields, 3),
            hash: text_field(&fields, 4),
            mime_type: text_field(&fields, 5),
        })
    }
}

/// `FileSendRequest` (`msg_type = 1`): describes the incoming or outgoing batch of files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileSendRequest {
    /// Protocol version (field 1, typically `1` or `2`).
    pub version: u32,
    /// Sender device name (field 2).
    pub device_name: String,
    /// Transfer task UUID (field 3).
    pub task_id: String,
    /// Optional preview thumbnail bytes (field 4).
    pub thumbnail: Vec<u8>,
    /// Files to be sent (repeated field 5).
    pub files: Vec<FileInfo>,
}

impl FileSendRequest {
    /// Encodes a `FileSendRequest` wrapped in `FileSendProtocol(type = 1)`.
    #[must_use]
    pub fn encode_envelope(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        if self.version != 0 {
            enc.varint(1, u64::from(self.version));
        }
        if !self.device_name.is_empty() {
            enc.text(2, &self.device_name);
        }
        if !self.task_id.is_empty() {
            enc.text(3, &self.task_id);
        }
        if !self.thumbnail.is_empty() {
            enc.bytes(4, &self.thumbnail);
        }
        for file in &self.files {
            enc.bytes(5, &file.encode());
        }
        FileSendProtocol {
            msg_type: TYPE_SEND_REQUEST,
            data: enc.into_vec(),
            version: 1,
        }
        .encode()
    }

    /// Decodes the inner `FileSendRequest` payload.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = pb::decode(bytes)?;
        let mut files = Vec::new();
        for field in &fields {
            if field.number == 5 {
                let raw = match &field.value {
                    pb::Field::Bytes(b) => b.as_slice(),
                    pb::Field::Text(t) => t.as_bytes(),
                    pb::Field::Varint(_) => continue,
                };
                if let Ok(info) = FileInfo::decode(raw) {
                    files.push(info);
                }
            }
        }
        Ok(Self {
            version: pb::varint(&fields, 1)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(1),
            device_name: text_field(&fields, 2),
            task_id: text_field(&fields, 3),
            thumbnail: pb::bytes(&fields, 4).unwrap_or_default().to_vec(),
            files,
        })
    }
}

/// `FileSendRequestResponse` (`msg_type = 2`): receiver accepts or rejects a transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSendRequestResponse {
    /// Protocol version echoed from `FileSendRequest` (field 1).
    pub version: u32,
    /// Optional task ID (field 2; omitted by `HyperConnectSDK` in its 6-byte accept reply).
    pub task_id: String,
    /// `0` = accepted, non-zero = reject reason (field 3).
    pub reject_reason: u32,
}

impl FileSendRequestResponse {
    /// Builds the standard accept response matching `HyperConnectSDK`'s 6-byte message.
    #[must_use]
    pub fn accept(version: u32) -> Self {
        Self {
            version: version.max(1),
            task_id: String::new(),
            reject_reason: 0,
        }
    }

    /// Accepts a request while binding the response to its task ID.
    ///
    /// The native receiver expects the request kind in field 1 and the task ID
    /// in field 2 as well as a zero reject reason.
    #[must_use]
    pub fn accept_with_task(version: u32, task_id: impl Into<String>) -> Self {
        Self {
            task_id: task_id.into(),
            ..Self::accept(version)
        }
    }

    /// Builds a rejection response.
    #[must_use]
    pub fn reject(version: u32, reason: u32) -> Self {
        Self {
            version: version.max(1),
            task_id: String::new(),
            reject_reason: reason.max(1),
        }
    }

    /// Encodes this response wrapped inside `FileSendProtocol(type = 2)`.
    #[must_use]
    pub fn encode_envelope(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        if self.version != 0 {
            enc.varint(1, u64::from(self.version));
        }
        if !self.task_id.is_empty() {
            enc.text(2, &self.task_id);
        }
        // Native senders require the accept/reject field to be present even
        // when its value is the protobuf default zero.
        enc.varint(3, u64::from(self.reject_reason));
        FileSendProtocol {
            msg_type: TYPE_SEND_REQUEST_RESPONSE,
            data: enc.into_vec(),
            // Native receivers/senders omit the optional outer version on
            // control replies. The inner request kind remains in field 1.
            version: 0,
        }
        .encode()
    }

    /// Decodes the inner `FileSendRequestResponse` payload.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = pb::decode(bytes)?;
        Ok(Self {
            version: pb::varint(&fields, 1)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0),
            task_id: text_field(&fields, 2),
            reject_reason: pb::varint(&fields, 3)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0),
        })
    }
}

/// `FileSendComplete` (`msg_type = 7`) or `FileSendCompleteResponse` (`msg_type = 8`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSendComplete {
    /// Protocol version (field 1).
    pub version: u32,
    /// Optional task ID (field 2).
    pub task_id: String,
}

impl FileSendComplete {
    /// Encodes as `FileSendProtocol(type = 7)` (sender -> receiver).
    #[must_use]
    pub fn encode_complete(&self) -> Vec<u8> {
        self.encode_with_type(TYPE_SEND_COMPLETE, u32::from(!self.task_id.is_empty()))
    }

    /// Encodes as `FileSendProtocol(type = 8)` (receiver -> sender).
    #[must_use]
    pub fn encode_response(&self) -> Vec<u8> {
        self.encode_with_type(TYPE_SEND_COMPLETE_RESPONSE, 0)
    }

    fn encode_with_type(&self, msg_type: u32, outer_version: u32) -> Vec<u8> {
        let mut enc = Encoder::new();
        if self.version != 0 {
            enc.varint(1, u64::from(self.version));
        }
        if !self.task_id.is_empty() {
            enc.text(2, &self.task_id);
        }
        FileSendProtocol {
            msg_type,
            data: enc.into_vec(),
            version: outer_version,
        }
        .encode()
    }

    /// Decodes the inner `FileSendComplete` / `FileSendCompleteResponse` payload.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = pb::decode(bytes)?;
        Ok(Self {
            version: pb::varint(&fields, 1)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(1),
            task_id: text_field(&fields, 2),
        })
    }
}

fn text_field(fields: &[pb::DecodedField], number: u32) -> String {
    pb::bytes(fields, number).map_or_default(|bytes| String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_and_complete_responses_encode_explicit_acceptance() {
        let accept = FileSendRequestResponse::accept(1).encode_envelope();
        assert_eq!(accept, [0x08, 0x02, 0x12, 0x04, 0x08, 0x01, 0x18, 0x00]);
        let outer = FileSendProtocol::decode(&accept).unwrap();
        assert_eq!(outer.msg_type, TYPE_SEND_REQUEST_RESPONSE);
        assert_eq!(outer.version, 0);
        let decoded = FileSendRequestResponse::decode(&outer.data).unwrap();
        assert_eq!(decoded.version, 1);
        assert_eq!(decoded.reject_reason, 0);

        let bound =
            FileSendRequestResponse::accept_with_task(1, "ADBF2369-3272-40EE-AC3F-5998E88ECD9A")
                .encode_envelope();
        let outer = FileSendProtocol::decode(&bound).unwrap();
        let decoded = FileSendRequestResponse::decode(&outer.data).unwrap();
        assert_eq!(decoded.version, 1);
        assert_eq!(decoded.task_id, "ADBF2369-3272-40EE-AC3F-5998E88ECD9A");
        assert_eq!(decoded.reject_reason, 0);

        let complete_resp = FileSendComplete {
            version: 1,
            task_id: String::new(),
        }
        .encode_response();
        assert_eq!(complete_resp, [0x08, 0x08, 0x12, 0x02, 0x08, 0x01]);

        let correlated_resp = FileSendComplete {
            version: 1,
            task_id: "ADBF2369-3272-40EE-AC3F-5998E88ECD9A".to_owned(),
        }
        .encode_response();
        let outer = FileSendProtocol::decode(&correlated_resp).unwrap();
        assert_eq!(outer.msg_type, TYPE_SEND_COMPLETE_RESPONSE);
        assert_eq!(
            FileSendComplete::decode(&outer.data).unwrap().task_id,
            "ADBF2369-3272-40EE-AC3F-5998E88ECD9A"
        );

        let complete = FileSendComplete {
            version: 1,
            task_id: "ADBF2369-3272-40EE-AC3F-5998E88ECD9A".to_owned(),
        }
        .encode_complete();
        assert_eq!(complete.len(), 46);
    }

    #[test]
    fn round_trips_file_send_request() {
        let req = FileSendRequest {
            version: 2,
            device_name: "Test Computer".to_owned(),
            task_id: "task-123".to_owned(),
            thumbnail: vec![0xff, 0xd8, 0xff],
            files: vec![FileInfo {
                name: "photo.jpg".to_owned(),
                size: 4_415_672,
                id: "file_id_0".to_owned(),
                hash: String::new(),
                mime_type: "image/jpeg".to_owned(),
            }],
        };
        let wire = req.encode_envelope();
        let outer = FileSendProtocol::decode(&wire).unwrap();
        assert_eq!(outer.msg_type, TYPE_SEND_REQUEST);
        assert_eq!(FileSendRequest::decode(&outer.data).unwrap(), req);
    }
}
