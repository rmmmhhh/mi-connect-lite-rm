//! Discovery metadata published by lyra over mDNS.
//!
//! Everything here was captured from the phone itself while its share sheet was
//! open. One response to `PTR _lyra-mdns._udp.local` contains:
//!
//! ```text
//! AN  PTR  _lyra-mdns._udp.local -> 1A2B3C4D._lyra-mdns._udp.local
//! AR  SRV  1A2B3C4D._lyra-mdns._udp.local -> 1A2B3C4D.local:5353
//! AR  TXT  1A2B3C4D._lyra-mdns._udp.local
//!       AppData=AkEBGis8TaGyAAjZP7dsAwEDGgoDAYwXAQEgIwAjApS4AglYaWFvbWkgOTk=
//!       MediumType=256
//!       CH=64
//!       DebugInfo={msg:hello, ifname:wlan0, v4:192.$)+.$.6, ...}
//!       TS=1795178817645
//! AR  A    1A2B3C4D.local -> 10.0.0.6
//! AR  AAAA 1A2B3C4D.local -> 2001:db8::1
//! ```
//!
//! Two details are worth calling out because they surprise:
//!
//! * The advertised **SRV port is 5353**, not a per-service port.
//! * The payload is **not one binary TXT blob**. It is five separate text keys,
//!   and the binary advert lives in `AppData` as base64.
//!
//! ## `AppData` TLV layout
//!
//! Both phone and computer adverts continue after a fixed header with
//! `tag: u8, len: u8, value[len]` records. Only two tags have a confirmed meaning:
//!
//! * `0x0a 0x03 0x01 <port:u16 big-endian>` — the UDP/KCP listener port.
//! * `0x02 <len> <utf8>` — the advertised device name.
//!
//! Any other record (such as `0x00`, `0x01`, `0x23`, `0x25`) is skipped, and
//! the device-name record is not assumed to be last. This matters because the
//! `0x00` record has been seen with lengths 2, 5 and 8, which shifts every
//! following offset. A fixed-offset reader mis-reads port `37977` as `384`
//! and cannot decode Chinese names with trailing records; see issue #2.

/// Fully qualified mDNS service type used by lyra.
pub const SERVICE_TYPE: &str = "_lyra-mdns._udp.local";

/// Service type without the `local.` domain, as used when querying.
pub const SERVICE_TYPE_SHORT: &str = "_lyra-mdns._udp";

/// Port advertised in the SRV record. This is the mDNS port, not a TCP port.
pub const ADVERTISED_PORT: u16 = 5353;

/// Discovery query interval the vendor stack uses by default, in milliseconds.
pub const DEFAULT_DISCOVERY_FREQUENCY_MS: u32 = 2000;

/// TXT key carrying the base64-encoded [`Advert`].
pub const TXT_KEY_APP_DATA: &str = "AppData";

/// TXT key carrying the medium type; `256` was observed from the phone.
pub const TXT_KEY_MEDIUM_TYPE: &str = "MediumType";

/// TXT key carrying a capability hash; `64` was observed from the phone. The
/// meaning of the number is not yet known.
pub const TXT_KEY_CAPABILITY_HASH: &str = "CH";

/// TXT key carrying a human-readable debug string.
///
/// The addresses inside it are obfuscated by the sender, so they must not be
/// used for anything; the `A` record is the authoritative address.
pub const TXT_KEY_DEBUG_INFO: &str = "DebugInfo";

/// TXT key carrying the sender's timestamp in milliseconds.
pub const TXT_KEY_TIMESTAMP: &str = "TS";

/// Medium type the phone reported.
pub const MEDIUM_TYPE_OBSERVED: u32 = 256;

/// A decoded `AppData` advert.
///
/// The bytes after the fixed header (`[02 41 01]`, then device id, then account
/// hash) are a sequence of `tag:u8, len:u8, value[len]` records; see the module
/// documentation. Unknown records are retained in [`Advert::as_bytes`] and
/// [`Advert::tail`] without being interpreted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advert {
    raw: Vec<u8>,
}

/// Where the device id sits inside the advert.
const ADVERT_DID_RANGE: std::ops::Range<usize> = 3..7;

/// Where the two-byte account hash sits inside the advert.
const ADVERT_ACCOUNT_HASH_RANGE: std::ops::Range<usize> = 7..9;

/// Tag of the device-name record (`02 <len> <utf8>`).
const TLV_TAG_NAME: u8 = 0x02;

/// Tag of the record whose three-byte value ends in the listener port.
const TLV_TAG_LINK_PORT: u8 = 0x0a;

/// Header length of a phone advert: magic + device id + account hash.
const PHONE_HEAD_LEN: usize = ADVERT_ACCOUNT_HASH_RANGE.end;

/// Error while walking the `tag:u8, len:u8, value[len]` records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TlvError {
    /// A record header or value runs past the end of the advert.
    #[error("advert TLV is truncated")]
    Truncated,
    /// The `0x0a` listener record does not have the observed `03 01 <port>` shape.
    #[error("advert link-port record is malformed")]
    MalformedLinkPort,
    /// The `0x02` device-name record is not valid UTF-8.
    #[error("advert model-name record is not valid UTF-8")]
    MalformedModelName,
}

/// A single `tag:u8, len:u8, value[len]` record within an advert tail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tlv<'a> {
    /// Record tag.
    pub tag: u8,
    /// Record value, without tag or length byte.
    pub value: &'a [u8],
    /// Byte range of the whole record (tag, length and value) inside the advert.
    pub range: std::ops::Range<usize>,
}

/// Walks the TLV records starting at `offset`, stopping at the first empty
/// record (`tag == 0 && len == 0`). A trailing zero pad after the last record
/// is ignored. Yields an error if any record is truncated.
pub fn walk_tlvs(bytes: &[u8], offset: usize) -> Result<Vec<Tlv<'_>>, TlvError> {
    let mut records = Vec::new();
    let mut cursor = offset;
    while cursor < bytes.len() {
        let Some(&tag) = bytes.get(cursor) else {
            break;
        };
        let Some(&len) = bytes.get(cursor + 1) else {
            return Err(TlvError::Truncated);
        };
        let len = usize::from(len);
        let start = cursor + 2;
        let end = start
            .checked_add(len)
            .filter(|end| *end <= bytes.len())
            .ok_or(TlvError::Truncated)?;
        if tag == 0 && len == 0 {
            break;
        }
        records.push(Tlv {
            tag,
            value: &bytes[start..end],
            range: cursor..end,
        });
        cursor = end;
    }
    Ok(records)
}

/// Something that went wrong decoding an advert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdvertError {
    /// The payload was too short to contain the fields that are known.
    #[error("advert is {0} bytes, too short to decode")]
    TooShort(usize),
    /// The base64 text was not valid.
    #[error("advert is not valid base64")]
    Base64,
    /// The advert tail was not a valid TLV sequence.
    #[error("invalid advert TLV: {0}")]
    Tlv(TlvError),
    /// The advert carried more than one record with the same meaning.
    #[error("advert repeats a known TLV tag ({tag:#04x})")]
    DuplicateTlvTag {
        /// Tag that appeared more than once.
        tag: u8,
    },
}

/// Framing the phone uses at the head of its advert.
pub const PHONE_MAGIC: [u8; 3] = [0x02, 0x41, 0x01];

/// Devices of this type describe themselves as tablets (`TYPE_PAD`).
pub const TYPE_PAD: u8 = 2;

/// Devices of this type describe themselves as Xiaomi PCs (`PC`, `vendorId = 34`).
pub const TYPE_PC: u8 = 4;

/// Devices of this type describe themselves as `iMac` (`isIMac()`).
pub const TYPE_IMAC: u8 = 13;

/// Devices of this type describe themselves as `MacBook` (`isMacBook()`).
pub const TYPE_COMPUTER: u8 = 14;

/// Devices of this type describe themselves as `Mac Studio` (`isMacStudio()`).
pub const TYPE_MAC_STUDIO: u8 = 15;

/// Devices of this type describe themselves as `Mac Mini` (`isMacMini()`).
pub const TYPE_MAC_MINI: u8 = 16;

/// Devices of this type describe themselves as `Mac Pro` (`isMacPro()`).
pub const TYPE_MAC_PRO: u8 = 17;

/// Devices of this type describe themselves as other PCs (`isOtherPc()`).
///
/// The phone renders this type with its built-in `ic_windows_pc` icon.
pub const TYPE_OTHER_PC: u8 = 21;

/// Returns whether `device_type` is one of the supported computer Lyra device types
/// (`4` Xiaomi PC, `13..=17` Mac models, or `21` Other PC).
#[must_use]
pub const fn is_computer_device_type(device_type: u8) -> bool {
    matches!(
        device_type,
        TYPE_PC
            | TYPE_IMAC
            | TYPE_COMPUTER
            | TYPE_MAC_STUDIO
            | TYPE_MAC_MINI
            | TYPE_MAC_PRO
            | TYPE_OTHER_PC
    )
}

/// A computer's advert, which has a different header from a phone's.
///
/// Captured from the vendor app on this machine:
///
/// ```text
/// 00 40<type>  version and device type (0e computer, 15 other PC)
/// 02 f7 2d 77  device id
/// <records>    TLV records (tag:u8, len:u8, value[len]):
///                00 08 d9 25 37 01 03 00 02 00    capability block (8-byte value `d9..02`)
///                0a 03 01 da f2                   listener port (big-endian)
///                01 01 80                         capability
///                02 17 "name in UTF-8"            device name
/// ```
///
/// The signed-in form inserts the two-byte account hash after the device id.
/// Every record after the fixed header is kept in [`ComputerAdvert::tail`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerAdvert {
    /// Device type byte; 14 for a `MacBook` and 21 for another PC such as Windows.
    pub device_type: u8,
    /// Device id.
    pub did: crate::did::DidShort,
    /// Optional two-byte account hash (`00 41 0e` when present, `00 40 0e` when absent).
    pub account_hash: Option<[u8; 2]>,
    /// TLV records after the fixed header, kept verbatim and in order.
    pub tail: Vec<u8>,
    /// The device name.
    pub name: String,
}

/// Something in a computer advert did not parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ComputerAdvertError {
    /// The bytes were not a computer advert.
    #[error("not a computer advert")]
    NotComputer,
    /// The advert ended before its fields did.
    #[error("advert is truncated")]
    Truncated,
    /// The device-name record was missing or not UTF-8.
    #[error("advert device name is missing or not valid UTF-8")]
    InvalidName,
    /// The TLV tail was malformed.
    #[error("invalid advert TLV: {0}")]
    Tlv(TlvError),
}

impl ComputerAdvert {
    /// Header length of the accountless `00 40 <type>` layout: version, flag,
    /// type and device id. The `00 08` reserved pair that follows is the first
    /// TLV record, not part of the header.
    pub const HEAD_LEN: usize = 7;
    /// Header length of the signed-in `00 41 <type>` layout: version, flag,
    /// type, device id and account hash.
    pub const ACCOUNT_HEAD_LEN: usize = 9;

    /// Constructs the observed computer advert without an account hash
    /// (`00 40 0e` on macOS, `00 40 15` on Windows).
    ///
    /// The capability bytes other than the KCP port retain the values observed
    /// in the reference Mac advertisement.
    #[must_use]
    pub fn without_account(did: crate::did::DidShort, name: &str, link_port: u16) -> Self {
        Self::build(did, None, name, link_port)
    }

    /// Constructs a signed-in computer advert carrying the two-byte `account_hash` (`00 41 0e`).
    #[must_use]
    pub fn with_account(
        did: crate::did::DidShort,
        account_hash: [u8; 2],
        name: &str,
        link_port: u16,
    ) -> Self {
        Self::build(did, Some(account_hash), name, link_port)
    }

    fn build(
        did: crate::did::DidShort,
        account_hash: Option<[u8; 2]>,
        name: &str,
        link_port: u16,
    ) -> Self {
        let mut tail = Vec::new();
        // Observed in the vendor Mac advert: a `0x00` record whose value is the
        // capability block `... 03 00 02` followed by a `00 0a 03 01 <port>`
        // listener record.
        tail.extend_from_slice(&[0x00, 0x08, 0xd9, 0x25, 0x37, 0x01, 0x03, 0x00, 0x02, 0x00]);
        push_link_port_tlv(&mut tail, link_port);
        tail.extend_from_slice(&[0x01, 0x01, 0x80]);
        push_name_tlv(&mut tail, name);
        Self {
            device_type: crate::platform::lyra_device_type(),
            did,
            account_hash,
            tail,
            name: name.to_owned(),
        }
    }

    /// Parses a computer advert (`00 40 <type>` or `00 41 <type>`), where
    /// `<type>` satisfies [`is_computer_device_type`].
    pub fn parse(bytes: &[u8]) -> Result<Self, ComputerAdvertError> {
        let (Some(&version), Some(&flag), Some(&device_type)) =
            (bytes.first(), bytes.get(1), bytes.get(2))
        else {
            return Err(ComputerAdvertError::NotComputer);
        };
        if version != 0x00 || !is_computer_device_type(device_type) {
            return Err(ComputerAdvertError::NotComputer);
        }
        let (head_len, account_hash) = match flag {
            0x40 => (Self::HEAD_LEN, None),
            0x41 => {
                if bytes.len() < Self::ACCOUNT_HEAD_LEN {
                    return Err(ComputerAdvertError::Truncated);
                }
                (Self::ACCOUNT_HEAD_LEN, Some([bytes[7], bytes[8]]))
            }
            _ => return Err(ComputerAdvertError::NotComputer),
        };
        let records = walk_tlvs(bytes, head_len).map_err(ComputerAdvertError::Tlv)?;
        let mut name = None;
        for record in &records {
            if record.tag == TLV_TAG_NAME {
                name = Some(
                    std::str::from_utf8(record.value)
                        .map(str::to_owned)
                        .map_err(|_| ComputerAdvertError::InvalidName)?,
                );
                break;
            }
        }
        let name = name.ok_or(ComputerAdvertError::InvalidName)?;
        let tail_end = records.last().map_or(head_len, |record| record.range.end);
        let mut did_bytes = [0_u8; 4];
        did_bytes.copy_from_slice(bytes.get(3..7).ok_or(ComputerAdvertError::Truncated)?);
        Ok(Self {
            device_type,
            did: crate::did::DidShort::from_bytes(did_bytes),
            account_hash,
            tail: bytes[head_len..tail_end].to_vec(),
            name,
        })
    }

    /// Updates the KCP listener port in the computer's capability block.
    pub fn set_link_port(&mut self, port: u16) -> Result<(), ComputerAdvertError> {
        let records = walk_tlvs(&self.tail, 0).map_err(ComputerAdvertError::Tlv)?;
        let mut replaced = false;
        if let Some(range) = records
            .into_iter()
            .find(|record| record.tag == TLV_TAG_LINK_PORT)
            .map(|record| record.range)
        {
            self.tail[range].copy_from_slice(&link_port_record(port));
            replaced = true;
        }
        if !replaced {
            push_link_port_tlv(&mut self.tail, port);
        }
        Ok(())
    }

    /// Re-emits the advert for another device, preserving the supplied capabilities
    /// and account hash (if any).
    #[must_use]
    pub fn rebadge(&self, did: crate::did::DidShort, name: &str) -> Vec<u8> {
        let head_len = if self.account_hash.is_some() {
            Self::ACCOUNT_HEAD_LEN
        } else {
            Self::HEAD_LEN
        };
        let tail = replace_name_tlv(&self.tail, name);
        let mut out = Vec::with_capacity(head_len + tail.len());
        out.push(0x00);
        out.push(if self.account_hash.is_some() {
            0x41
        } else {
            0x40
        });
        out.push(self.device_type);
        out.extend_from_slice(did.as_bytes());
        if let Some(hash) = self.account_hash {
            out.extend_from_slice(&hash);
        }
        out.extend_from_slice(&tail);
        out
    }

    /// Renders as base64, the form a `TXT` record carries.
    #[must_use]
    pub fn to_base64(&self, did: crate::did::DidShort, name: &str) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(self.rebadge(did, name))
    }
}

/// Builds a validated `0a 03 01 <port>` listener record.
fn link_port_record(port: u16) -> [u8; 5] {
    let [high, low] = port.to_be_bytes();
    [TLV_TAG_LINK_PORT, 0x03, 0x01, high, low]
}

/// Appends a listener-port record.
fn push_link_port_tlv(tail: &mut Vec<u8>, port: u16) {
    tail.extend_from_slice(&link_port_record(port));
}

/// Appends a device-name record, truncating on a UTF-8 character boundary so the
/// length fits in one byte.
fn push_name_tlv(tail: &mut Vec<u8>, name: &str) {
    let (len, raw) = encode_name_value(name);
    tail.push(TLV_TAG_NAME);
    tail.push(len);
    tail.extend_from_slice(raw);
}

/// Encodes a device name as TLV value bytes, truncating on a UTF-8 character
/// boundary so the one-byte length can always describe the content. Returns
/// the declared length and the bytes; callers must store both together or
/// they will publish a record that claims more bytes than it carries.
fn encode_name_value(name: &str) -> (u8, &[u8]) {
    let raw = name.as_bytes();
    let mut keep = raw.len().min(u8::MAX as usize);
    while !name.is_char_boundary(keep) {
        keep -= 1;
    }
    let declared = u8::try_from(keep).unwrap_or(u8::MAX);
    (declared, &raw[..keep])
}

/// Extracts the listener port from a TLV sequence. A malformed record or an
/// unexpected shape is `None`, never a guess at some neighbouring field.
fn tlv_link_port(tail: &[u8]) -> Option<u16> {
    let records = walk_tlvs(tail, 0).ok()?;
    let mut port = None;
    for record in records {
        if record.tag != TLV_TAG_LINK_PORT {
            continue;
        }
        if port.is_some() {
            return None;
        }
        let [0x01, high, low] = record.value else {
            return None;
        };
        port = Some(u16::from_be_bytes([*high, *low]));
    }
    port
}

/// Extracts the first `0x02` device-name record as UTF-8.
fn tlv_model_name(tail: &[u8]) -> Option<&str> {
    let records = walk_tlvs(tail, 0).ok()?;
    records
        .into_iter()
        .find(|record| record.tag == TLV_TAG_NAME)
        .and_then(|record| std::str::from_utf8(record.value).ok())
}

/// Replaces the first name record in place, preserving every other record and
/// record order. Appends one when the tail has none.
fn replace_name_tlv(tail: &[u8], name: &str) -> Vec<u8> {
    let Ok(records) = walk_tlvs(tail, 0) else {
        // A malformed tail is not rewritten: appending a record would make the
        // payload look valid while every other field is still shifted.
        return tail.to_vec();
    };
    let mut out = tail.to_vec();
    let Some(record) = records
        .into_iter()
        .find(|record| record.tag == TLV_TAG_NAME)
    else {
        push_name_tlv(&mut out, name);
        return out;
    };
    let (len, raw) = encode_name_value(name);
    let replacement = [TLV_TAG_NAME, len].into_iter().chain(raw.iter().copied());
    out.splice(record.range, replacement);
    out
}

impl Advert {
    /// Wraps raw advert bytes.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, AdvertError> {
        if bytes.len() < ADVERT_ACCOUNT_HASH_RANGE.end {
            return Err(AdvertError::TooShort(bytes.len()));
        }
        // Validate the TLV tail once, so malformed broadcasts are rejected at
        // decode time instead of silently yielding shifted fields later. A
        // computer advert uses a longer fixed header, so its tail starts later;
        // the `Advert` itself stays shape-agnostic for devices other than this
        // local build, which keeps capability bytes opaque.
        let start = Self::tail_start(&bytes)?;
        let records = walk_tlvs(&bytes, start).map_err(AdvertError::Tlv)?;
        if records
            .iter()
            .filter(|record| record.tag == TLV_TAG_LINK_PORT)
            .count()
            > 1
        {
            return Err(AdvertError::DuplicateTlvTag {
                tag: TLV_TAG_LINK_PORT,
            });
        }
        if records
            .iter()
            .any(|record| record.tag == TLV_TAG_LINK_PORT && !matches!(record.value, [0x01, _, _]))
        {
            return Err(AdvertError::Tlv(TlvError::MalformedLinkPort));
        }
        if records
            .iter()
            .any(|record| record.tag == TLV_TAG_NAME && std::str::from_utf8(record.value).is_err())
        {
            return Err(AdvertError::Tlv(TlvError::MalformedModelName));
        }
        Ok(Self { raw: bytes })
    }

    /// Where the TLV records begin for this payload shape.
    ///
    /// Phone adverts start after magic + device id + account hash. Computer
    /// adverts put device type, reserved bytes and a longer opaque prefix
    /// before the records, so they use the computer header length.
    fn tail_start(raw: &[u8]) -> Result<usize, AdvertError> {
        let (Some(&version), Some(&flag), Some(&device_type)) =
            (raw.first(), raw.get(1), raw.get(2))
        else {
            return Ok(PHONE_HEAD_LEN);
        };
        if version == 0x00 && is_computer_device_type(device_type) && matches!(flag, 0x40 | 0x41) {
            // What follows the device id (and optional account hash) is a
            // TLV list whose first observed record is `00 08 d9 25 37 01 03
            // 00 02`: a normal 9-byte record, not an extra reserved pair.
            let head_len = if flag == 0x41 {
                ComputerAdvert::ACCOUNT_HEAD_LEN
            } else {
                ComputerAdvert::HEAD_LEN
            };
            if raw.len() < head_len {
                return Err(AdvertError::TooShort(raw.len()));
            }
            Ok(head_len)
        } else {
            Ok(PHONE_HEAD_LEN)
        }
    }

    /// Decodes the base64 text found in the `AppData` TXT value.
    pub fn from_base64(text: &str) -> Result<Self, AdvertError> {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .map_err(|_| AdvertError::Base64)?;
        Self::from_bytes(bytes)
    }

    /// Builds a structurally valid phone-shaped advert for testing.
    ///
    /// The framing, device id, account hash, listener port and UTF-8 name are
    /// filled in as TLV records. The capability records are minimal placeholders:
    /// this is enough to exercise a browser, but **whether a real phone accepts
    /// it is unverified**.
    #[must_use]
    pub fn synthetic(
        did: crate::did::DidShort,
        account_hash: [u8; 2],
        model: &str,
        link_port: u16,
    ) -> Self {
        let mut raw = vec![0_u8; ADVERT_ACCOUNT_HASH_RANGE.end];
        // Framing observed at the head of every captured advert.
        raw[0] = 0x02;
        raw[1] = 0x41;
        raw[2] = 0x01;
        raw[ADVERT_DID_RANGE].copy_from_slice(did.as_bytes());
        raw[ADVERT_ACCOUNT_HASH_RANGE].copy_from_slice(&account_hash);
        push_link_port_tlv(&mut raw, link_port);
        push_name_tlv(&mut raw, model);
        Self { raw }
    }

    /// Re-badges this advert for another device.
    ///
    /// Carries over every record after the device id/account hash, including
    /// unknown trailing records, and replaces only the device id, the account
    /// hash and the `0x02` device-name TLV in place.
    #[must_use]
    pub fn rebadge(&self, did: crate::did::DidShort, account_hash: [u8; 2], model: &str) -> Self {
        let tail = replace_name_tlv(&self.raw[PHONE_HEAD_LEN..], model);
        let mut raw = Vec::with_capacity(PHONE_HEAD_LEN + tail.len());
        raw.extend_from_slice(&self.raw[..PHONE_HEAD_LEN]);
        raw[ADVERT_DID_RANGE].copy_from_slice(did.as_bytes());
        raw[ADVERT_ACCOUNT_HASH_RANGE].copy_from_slice(&account_hash);
        raw.extend_from_slice(&tail);
        Self { raw }
    }

    /// The raw bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.raw
    }

    /// KCP listener port inside the advert, as the `0a 03 01 <u16 big-endian>`
    /// TLV record.
    ///
    /// The port record is located by walking the TLV tail, not by a fixed
    /// offset: the `0x00` record before it varies in length between devices
    /// and ROMs. Returns `None` when the record is absent, malformed or zero.
    #[must_use]
    pub fn link_port(&self) -> Option<u16> {
        let start = Self::tail_start(&self.raw).ok()?;
        let port = tlv_link_port(&self.raw[start..]);
        // Port 0 is not something a peer listens on; treat it as absent.
        port.filter(|port| *port != 0)
    }

    /// The device id carried in the advert.
    #[must_use]
    pub fn device_id(&self) -> crate::did::DidShort {
        let mut bytes = [0_u8; 4];
        bytes.copy_from_slice(&self.raw[ADVERT_DID_RANGE]);
        crate::did::DidShort::from_bytes(bytes)
    }

    /// The two-byte account hash: the same value the phone and this Mac share
    /// when both are signed in to one Xiaomi account.
    #[must_use]
    pub fn account_hash(&self) -> [u8; 2] {
        [
            self.raw[ADVERT_ACCOUNT_HASH_RANGE.start],
            self.raw[ADVERT_ACCOUNT_HASH_RANGE.end - 1],
        ]
    }

    /// The advertised device name, decoded from the `0x02 <len> <utf8>` TLV
    /// record wherever it appears in the tail. Chinese/UTF-8 names and records
    /// after the name are supported.
    #[must_use]
    pub fn model_name(&self) -> Option<&str> {
        let start = Self::tail_start(&self.raw).ok()?;
        tlv_model_name(&self.raw[start..])
    }

    /// Device type reported by a computer advert (`4` for `TYPE_PC`, `13..=17`
    /// for Mac types, `21` for `TYPE_OTHER_PC`), or `None` for phone adverts.
    #[must_use]
    pub fn computer_device_type(&self) -> Option<u8> {
        let (Some(&version), Some(&flag), Some(&device_type)) =
            (self.raw.first(), self.raw.get(1), self.raw.get(2))
        else {
            return None;
        };
        if version == 0x00 && matches!(flag, 0x40 | 0x41) && is_computer_device_type(device_type) {
            Some(device_type)
        } else {
            None
        }
    }

    /// Checks whether this advert is structurally valid and what is wrong if not.
    pub fn open(&self) -> Result<Vec<Tlv<'_>>, TlvError> {
        let start = Self::tail_start(&self.raw).map_err(|_| TlvError::Truncated)?;
        walk_tlvs(&self.raw, start)
    }
}

/// Encodes raw `AppData` bytes the way a peer publishes them, for tests in
/// dependent crates that only need to build a malformed advert vector.
#[cfg(any(test, debug_assertions))]
#[must_use]
pub fn encode_appdata(raw: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(raw)
}

/// A complete set of TXT values published for one instance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TxtRecord {
    /// The decoded `AppData` advert, when it is the phone's shape.
    pub advert: Option<Advert>,
    /// Why the `AppData` advert could not be decoded, when it could not.
    ///
    /// Discovery reports this instead of silently falling back to a perhaps
    /// shifted field, so a malformed broadcast is visible in logs and tests.
    pub advert_error: Option<AdvertError>,
    /// The `AppData` exactly as it will be published.
    ///
    /// A computer advert is a different shape from a phone's, so it cannot go through
    /// `advert`. Keeping the encoded form lets either be advertised without the TXT
    /// layer needing to know which.
    pub appdata_base64: Option<String>,
    /// `MediumType`, when present.
    pub medium_type: Option<u32>,
    /// `CH`, when present.
    pub capability_hash: Option<u32>,
    /// `TS`, when present.
    pub timestamp_ms: Option<u64>,
    /// `DebugInfo`, when present.
    pub debug_info: Option<String>,
}

impl TxtRecord {
    /// Applies one `key=value` TXT entry.
    ///
    /// Unknown keys are ignored so that a newer peer does not break browsing.
    pub fn insert(&mut self, key: &str, value: &str) {
        match key {
            TXT_KEY_APP_DATA => {
                self.appdata_base64 = Some(value.to_owned());
                match Advert::from_base64(value) {
                    Ok(advert) => {
                        self.advert = Some(advert);
                        self.advert_error = None;
                    }
                    Err(error) => {
                        self.advert = None;
                        self.advert_error = Some(error);
                    }
                }
            }
            TXT_KEY_MEDIUM_TYPE => {
                if let Ok(parsed) = value.parse() {
                    self.medium_type = Some(parsed);
                }
            }
            TXT_KEY_CAPABILITY_HASH => {
                if let Ok(parsed) = value.parse() {
                    self.capability_hash = Some(parsed);
                }
            }
            TXT_KEY_TIMESTAMP => {
                if let Ok(parsed) = value.parse() {
                    self.timestamp_ms = Some(parsed);
                }
            }
            TXT_KEY_DEBUG_INFO => self.debug_info = Some(value.to_owned()),
            _ => {}
        }
    }

    /// The entries to publish, in a stable order.
    #[must_use]
    pub fn entries(&self) -> Vec<(String, String)> {
        let mut entries = Vec::new();
        if let Some(encoded) = &self.appdata_base64 {
            entries.push((TXT_KEY_APP_DATA.to_owned(), encoded.clone()));
        } else if let Some(advert) = &self.advert {
            use base64::Engine as _;
            let encoded = base64::engine::general_purpose::STANDARD.encode(advert.as_bytes());
            entries.push((TXT_KEY_APP_DATA.to_owned(), encoded));
        }
        if let Some(medium_type) = self.medium_type {
            entries.push((TXT_KEY_MEDIUM_TYPE.to_owned(), medium_type.to_string()));
        }
        if let Some(capability_hash) = self.capability_hash {
            entries.push((
                TXT_KEY_CAPABILITY_HASH.to_owned(),
                capability_hash.to_string(),
            ));
        }
        if let Some(debug_info) = &self.debug_info {
            entries.push((TXT_KEY_DEBUG_INFO.to_owned(), debug_info.clone()));
        }
        if let Some(timestamp_ms) = self.timestamp_ms {
            entries.push((TXT_KEY_TIMESTAMP.to_owned(), timestamp_ms.to_string()));
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured verbatim from the phone on this network.
    const SAMPLE_B64: &str = "AkEBGis8TaGyAAjZP7dsAwEDGgoDAYwXAQEgIwAjApS4AglYaWFvbWkgOTk=";

    /// Issue #2 shape: the `0x00` record is 5 bytes instead of 8, so the
    /// listener record sits at 0x13 and the name is a 18-byte UTF-8 record
    /// followed by two `0x25` trailing records. 50 bytes total. DID, account
    /// hash and name are re-drawn, layout and lengths kept.
    fn issue_shaped_advert() -> Vec<u8> {
        let mut raw = vec![0x02, 0x41, 0x01, 0x11, 0x22, 0x33, 0x44, 0xa1, 0xb2];
        raw.extend_from_slice(&[0x00, 0x05, 0x19, 0x2f, 0x17, 0x0b, 0x03]);
        raw.extend_from_slice(&[0x0a, 0x03, 0x01, 0x94, 0x59]);
        raw.extend_from_slice(&[0x01, 0x01, 0x80]);
        raw.extend_from_slice(&[0x02, 0x12]);
        raw.extend_from_slice("Xiaomi 13 Test Box".as_bytes());
        raw.extend_from_slice(&[0x25, 0x01, 0x04, 0x25, 0x01, 0x01]);
        assert_eq!(raw.len(), 50);
        raw
    }

    /// A Chinese UTF-8 name with trailing records, as reported for Xiaomi 13
    /// in issue #2. The base64 in the issue was redacted to a different length
    /// (18 bytes), so the name here is 18 UTF-8 bytes and the record lengths
    /// add up to a total of 52 bytes: 9 header + 7 + 5 + 3 + 20 + 6.
    fn chinese_name_advert() -> Vec<u8> {
        let mut raw = issue_shaped_advert();
        // Replace the 18-byte ASCII name record with a 20-byte UTF-8 record:
        // "小米13手机测试" is 20 UTF-8 bytes.
        let name = "小米13手机测试".as_bytes();
        assert_eq!(name.len(), 20);
        let start = raw
            .windows(2)
            .position(|window| window == b"\x02\x12")
            .expect("name record");
        raw[start..start + 2].copy_from_slice(&[0x02, 0x14]);
        raw.splice(start + 2..start + 2 + 18, name.iter().copied());
        assert_eq!(raw.len(), 52);
        raw
    }

    /// A different shape again: no `0x00` record at all, name before the port.
    fn reordered_advert() -> Vec<u8> {
        let mut raw = vec![0x02, 0x41, 0x01, 0xaa, 0xbb, 0xcc, 0xdd, 0x12, 0x34];
        raw.extend_from_slice(&[0x01, 0x01, 0x80]);
        raw.extend_from_slice(&[0x02, 0x06]);
        raw.extend_from_slice("手机".as_bytes());
        raw.extend_from_slice(&[0x0a, 0x03, 0x01, 0x12, 0x34]);
        raw
    }

    #[test]
    fn independent_computer_advert_carries_its_identity_and_listener() {
        let did = crate::did::DidShort::from_bytes([0x11, 0x22, 0x33, 0x44]);
        let name = format!("x{}", "相机".repeat(50));
        let advert = ComputerAdvert::without_account(did, &name, 0xdaf2);
        let raw = advert.rebadge(advert.did, &advert.name);
        assert_eq!(
            &raw[..9],
            &[
                0,
                0x40,
                crate::platform::lyra_device_type(),
                0x11,
                0x22,
                0x33,
                0x44,
                0,
                8
            ]
        );
        let port = raw
            .windows(5)
            .position(|window| window.starts_with(&[0x0A, 0x03, 0x01]))
            .expect("port record");
        assert_eq!(&raw[port..port + 5], &[0x0A, 0x03, 0x01, 0xda, 0xf2]);
        assert_eq!(raw[port + 5..port + 8], [0x01, 0x01, 0x80]);
        assert_eq!(ComputerAdvert::parse(&raw).unwrap().name, &name[..253]);
    }

    #[test]
    fn a_computer_advert_parses_and_rebadges() {
        // Shape taken from a captured computer advert, with the name replaced.
        let mut raw = vec![0x00, 0x40, TYPE_COMPUTER, 0x0F, 0x1E, 0x2D, 0x3C];
        raw.extend_from_slice(&[0x00, 0x08, 0xD9, 0x25, 0x37, 0x01, 0x03, 0x00, 0x02, 0x00]);
        raw.extend_from_slice(&[0x0A, 0x03, 0x01, 0xDA, 0xF2]);
        raw.extend_from_slice(&[0x01, 0x01, 0x80]);
        let name = "Test Laptop";
        raw.push(0x02);
        raw.push(u8::try_from(name.len()).unwrap());
        raw.extend_from_slice(name.as_bytes());

        let advert = ComputerAdvert::parse(&raw).expect("parses");
        assert_eq!(advert.device_type, TYPE_COMPUTER);
        assert_eq!(advert.did.to_text(), "0F1E2D3C");
        assert_eq!(advert.name, name);
        let other = crate::did::DidShort::parse("1A2B3C4D").expect("did");
        let rebadged = advert.rebadge(other, "mcl");
        let back = ComputerAdvert::parse(&rebadged).expect("parses");
        assert_eq!(back.did.to_text(), "1A2B3C4D");
        assert_eq!(back.name, "mcl");
        // Every record after the name (here none) and the unknown `0x00 0x08`
        // and `0x01 0x01 0x80` records must survive.
        let find = |needle: &[u8]| {
            back.tail
                .windows(needle.len())
                .position(|window| window == needle)
                .unwrap_or_else(|| panic!("missing record {needle:02x?}"))
        };
        assert_eq!(
            &back.tail[find(&[0xD9, 0x25, 0x37])..][..5],
            &[0xD9, 0x25, 0x37, 0x01, 0x03]
        );
        assert_eq!(
            &back.tail[find(&[0x0A, 0x03, 0x01])..][..5],
            &[0x0A, 0x03, 0x01, 0xda, 0xf2]
        );
        assert_eq!(
            &back.tail[find(&[0x01, 0x01, 0x80])..][..3],
            &[0x01, 0x01, 0x80]
        );
        assert_eq!(
            &back.tail[find(&[0x02, 0x03, b'm'])..][..5],
            &[0x02, 0x03, b'm', b'c', b'l']
        );

        // This is the base64 a TXT record would carry.
        let b64 = advert.to_base64(other, "mcl");
        assert_ne!(b64.len(), 0);
        let decoded = {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .expect("valid base64")
        };
        assert_eq!(ComputerAdvert::parse(&decoded).expect("parses").name, "mcl");
        assert_eq!(
            Advert::from_bytes(decoded).unwrap().link_port(),
            Some(0xdaf2)
        );

        let mut patched = advert;
        patched.set_link_port(60731).unwrap();
        let patched = patched.rebadge(other, "mcl");
        let patched_port = patched
            .windows(5)
            .position(|window| window.starts_with(&[0x0A, 0x03, 0x01]))
            .expect("port record");
        assert_eq!(
            &patched[patched_port..patched_port + 5],
            &[0x0A, 0x03, 0x01, 0xed, 0x3b]
        );
        assert_eq!(&patched[7..20], &rebadged[7..20]);
        assert_eq!(&patched[25..], &rebadged[25..]);
        assert_eq!(
            Advert::from_bytes(patched).unwrap().link_port(),
            Some(60731)
        );
    }

    #[test]
    fn a_phone_advert_is_not_read_as_a_computer_one() {
        let phone = Advert::from_base64(SAMPLE_B64).expect("phone advert");
        assert!(ComputerAdvert::parse(phone.as_bytes()).is_err());
    }

    #[test]
    fn a_truncated_computer_advert_is_refused() {
        let raw = vec![0x00, 0x40, TYPE_COMPUTER, 0x0F, 0x1E, 0x2D, 0x3C];
        assert!(ComputerAdvert::parse(&raw).is_err());
    }

    #[test]
    fn the_captured_advert_carries_the_live_link_port() {
        // Three captures from different sessions all advertise 35863 here, and the
        // phone's link was running on exactly that port at the time.
        let advert = Advert::from_base64(SAMPLE_B64).expect("decodes");
        assert_eq!(advert.link_port(), Some(35_863));
    }

    #[test]
    fn a_short_advert_has_no_port() {
        // Only the fixed header: no TLV tail to search, and no invented port.
        let short = vec![0_u8; ADVERT_ACCOUNT_HASH_RANGE.end];
        let advert = Advert::from_bytes(short).expect("long enough for the fixed fields");
        assert_eq!(advert.link_port(), None);
        assert_eq!(advert.model_name(), None);
    }

    #[test]
    fn decodes_the_captured_advert() {
        let advert = Advert::from_base64(SAMPLE_B64).expect("decodes");
        assert_eq!(advert.as_bytes().len(), 44);
        assert_eq!(
            advert.as_bytes(),
            &[
                0x02, 0x41, 0x01, 0x1a, 0x2b, 0x3c, 0x4d, 0xa1, 0xb2, 0x00, 0x08, 0xd9, 0x3f, 0xb7,
                0x6c, 0x03, 0x01, 0x03, 0x1a, 0x0a, 0x03, 0x01, 0x8c, 0x17, 0x01, 0x01, 0x20, 0x23,
                0x00, 0x23, 0x02, 0x94, 0xb8, 0x02, 0x09, 0x58, 0x69, 0x61, 0x6f, 0x6d, 0x69, 0x20,
                0x39, 0x39,
            ]
        );
    }

    #[test]
    fn advert_device_id_matches_the_instance_label() {
        let advert = Advert::from_base64(SAMPLE_B64).expect("decodes");
        assert_eq!(advert.device_id().to_text(), "1A2B3C4D");
    }

    #[test]
    fn advert_account_hash_matches_the_vendor_log() {
        // The vendor app logs `new uid_hash A1B2` for this account.
        let advert = Advert::from_base64(SAMPLE_B64).expect("decodes");
        assert_eq!(advert.account_hash(), [0xA1, 0xB2]);
    }

    #[test]
    fn variable_capabilities_utf8_and_trailing_attributes() {
        let mut bytes = Advert::from_base64(SAMPLE_B64).unwrap().as_bytes()[..34].to_vec();
        bytes[10] = 9;
        bytes.insert(19, 0x20);
        let name = "测试的Xiaomi Pad 6 Pro";
        bytes.push(u8::try_from(name.len()).unwrap());
        bytes.extend_from_slice(name.as_bytes());
        bytes.extend_from_slice(&[0x26, 1, 4]);
        let advert = Advert::from_bytes(bytes).unwrap();
        assert_eq!(advert.link_port(), Some(35863));
        assert_eq!(advert.model_name(), Some(name));
        let new = advert.rebadge(advert.device_id(), [0, 0], "平板");
        assert_eq!(new.model_name(), Some("平板"));
        assert!(new.as_bytes().ends_with(&[0x26, 1, 4]));
    }

    #[test]
    fn advert_model_name_is_the_phone_model() {
        let advert = Advert::from_base64(SAMPLE_B64).expect("decodes");
        assert_eq!(advert.model_name(), Some("Xiaomi 99"));
    }

    #[test]
    fn a_phone_advert_with_a_short_leading_record_keeps_its_port_and_name() {
        let advert = Advert::from_bytes(issue_shaped_advert()).expect("decodes the 50-byte shape");
        // The real listener is 0x9459 at 0x13; the old fixed offset 0x16 read
        // `01 80` from the next record and reported 384.
        assert_eq!(advert.link_port(), Some(37_977));
        assert_eq!(advert.model_name(), Some("Xiaomi 13 Test Box"));
        assert_eq!(advert.device_id().to_text(), "11223344");
        assert_eq!(advert.account_hash(), [0xA1, 0xB2]);
    }

    #[test]
    fn a_chinese_utf8_name_with_trailing_records_is_decoded() {
        let advert = Advert::from_bytes(chinese_name_advert()).expect("decodes UTF-8 name");
        assert_eq!(advert.link_port(), Some(37_977));
        assert_eq!(advert.model_name(), Some("小米13手机测试"));
    }

    #[test]
    fn rebadging_keeps_records_after_the_name() {
        let source = Advert::from_bytes(issue_shaped_advert()).expect("decodes");
        let target = crate::did::DidShort::parse("0F1E2D3C").unwrap();
        let rebadged = source.rebadge(target, [0x12, 0x34], "新电脑");
        assert_eq!(rebadged.model_name(), Some("新电脑"));
        assert_eq!(rebadged.link_port(), Some(37_977));
        assert!(
            rebadged
                .as_bytes()
                .ends_with(&[0x25, 0x01, 0x04, 0x25, 0x01, 0x01]),
            "unknown records after the name must survive rebadging"
        );
        // The same layout is preserved: only the name record's length changes.
        assert_eq!(rebadged.as_bytes()[24], 0x02);
        assert_eq!(rebadged.as_bytes()[25], 9);
    }

    #[test]
    fn tlvs_are_located_by_tag_not_by_field_order() {
        let advert = Advert::from_bytes(reordered_advert()).expect("decodes");
        assert_eq!(advert.model_name(), Some("手机"));
        assert_eq!(advert.link_port(), Some(0x1234));
    }

    #[test]
    fn a_name_record_may_be_followed_by_unknown_records() {
        let raw = reordered_advert();
        let mut with_tail = raw.clone();
        with_tail.extend_from_slice(&[0x7e, 0x02, 0x01, 0x02]);
        let advert = Advert::from_bytes(with_tail).expect("decodes");
        assert_eq!(advert.model_name(), Some("手机"));
        let rebadged = advert.rebadge(advert.device_id(), [0x12, 0x34], "mcl");
        assert!(rebadged.as_bytes().ends_with(&[0x7e, 0x02, 0x01, 0x02]));
    }

    #[test]
    fn malformed_tlvs_are_rejected_instead_of_reading_adjacent_fields() {
        let mut truncated = issue_shaped_advert();
        truncated.truncate(30);
        assert_eq!(
            Advert::from_bytes(truncated),
            Err(AdvertError::Tlv(TlvError::Truncated))
        );

        let mut bad_length = issue_shaped_advert();
        // Make the `0x00` record claim more bytes than the advert holds. The
        // original 50-byte advert stays intact: its old 0x16 reader would keep
        // reporting 384 here, so only a TLV walk catches the broken length.
        let first_record = &bad_length[PHONE_HEAD_LEN..];
        assert_eq!(first_record[0], 0x00);
        let length_at = PHONE_HEAD_LEN + 1;
        bad_length[length_at] = 0xff;
        assert_eq!(bad_length.len(), 50);
        assert_eq!(
            Advert::from_bytes(bad_length),
            Err(AdvertError::Tlv(TlvError::Truncated))
        );
    }

    #[test]
    fn malformed_known_records_are_refused_not_guessed() {
        let mut no_port = issue_shaped_advert();
        let port_at = no_port
            .windows(5)
            .position(|window| window.starts_with(&[0x0a, 0x03, 0x01]));
        if let Some(port_at) = port_at {
            no_port[port_at] = 0x7e;
        }
        assert_eq!(Advert::from_bytes(no_port).unwrap().link_port(), None);

        let mut bad_port_value = issue_shaped_advert();
        let port_at = bad_port_value
            .windows(5)
            .position(|window| window.starts_with(&[0x0a, 0x03, 0x01]))
            .expect("port record");
        bad_port_value[port_at + 2] = 0x02;
        assert_eq!(
            Advert::from_bytes(bad_port_value),
            Err(AdvertError::Tlv(TlvError::MalformedLinkPort))
        );

        let mut bad_name = issue_shaped_advert();
        let name_at = bad_name
            .windows(2)
            .position(|window| window == b"\x02\x12")
            .expect("name record");
        bad_name[name_at + 2..name_at + 4].copy_from_slice(&[0xff, 0xfe]);
        assert_eq!(
            Advert::from_bytes(bad_name),
            Err(AdvertError::Tlv(TlvError::MalformedModelName))
        );
    }

    #[test]
    fn duplicate_listener_records_are_refused() {
        let mut raw = issue_shaped_advert();
        raw.extend_from_slice(&[0x0a, 0x03, 0x01, 0x12, 0x34]);
        assert_eq!(
            Advert::from_bytes(raw),
            Err(AdvertError::DuplicateTlvTag {
                tag: TLV_TAG_LINK_PORT
            })
        );
    }

    #[test]
    fn rebadging_replaces_the_understood_fields() {
        let source = Advert::from_base64(SAMPLE_B64).expect("decodes");
        let target = crate::did::DidShort::parse("0F1E2D3C").unwrap();
        let rebadged = source.rebadge(target, [0x12, 0x34], "mi-connect-lite");

        assert_eq!(rebadged.device_id(), target);
        assert_eq!(rebadged.account_hash(), [0x12, 0x34]);
        assert_eq!(rebadged.model_name(), Some("mi-connect-lite"));
        // The framing bytes before the device id are carried over untouched.
        assert_eq!(
            &rebadged.as_bytes()[..ADVERT_DID_RANGE.start],
            &source.as_bytes()[..ADVERT_DID_RANGE.start]
        );
        // Everything before the name record is carried over untouched.
        let source_tail = &source.as_bytes()[PHONE_HEAD_LEN..];
        let name_start = source_tail
            .windows(2)
            .position(|window| window[0] == TLV_TAG_NAME && window[1] == 9)
            .expect("name record");
        assert_eq!(
            &rebadged.as_bytes()[PHONE_HEAD_LEN..PHONE_HEAD_LEN + name_start],
            &source_tail[..name_start]
        );
        assert_eq!(rebadged.link_port(), source.link_port());
    }

    #[test]
    fn rebadging_an_advert_without_a_model_appends_one() {
        let bare = Advert::from_bytes(vec![0x02, 0x41, 0x01, 1, 2, 3, 4, 5, 6]).expect("builds");
        let bare = Advert { raw: bare.raw };
        let target = crate::did::DidShort::parse("0F1E2D3C").unwrap();
        let rebadged = bare.rebadge(target, [0xAA, 0xBB], "mcl");
        assert_eq!(rebadged.device_id(), target);
        assert_eq!(rebadged.account_hash(), [0xAA, 0xBB]);
        assert_eq!(rebadged.model_name(), Some("mcl"));
    }

    #[test]
    fn rejects_short_payloads() {
        assert_eq!(
            Advert::from_bytes(vec![0, 1, 2]),
            Err(AdvertError::TooShort(3))
        );
    }

    #[test]
    fn rejects_invalid_base64() {
        assert_eq!(
            Advert::from_base64("not base64!!"),
            Err(AdvertError::Base64)
        );
    }

    #[test]
    fn txt_record_round_trips_the_observed_entries() {
        let mut record = TxtRecord::default();
        record.insert(TXT_KEY_APP_DATA, SAMPLE_B64);
        record.insert(TXT_KEY_MEDIUM_TYPE, "256");
        record.insert(TXT_KEY_CAPABILITY_HASH, "64");
        record.insert(TXT_KEY_DEBUG_INFO, "{msg:hello, ifname:wlan0}");
        record.insert(TXT_KEY_TIMESTAMP, "1795178817645");
        record.insert("UnknownKey", "ignored");

        assert_eq!(record.medium_type, Some(256));
        assert_eq!(record.capability_hash, Some(64));
        assert_eq!(record.timestamp_ms, Some(1_795_178_817_645));
        assert!(record.advert.is_some());

        let entries = record.entries();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].0, TXT_KEY_APP_DATA);

        // Re-parsing what we would publish gives the same record back.
        let mut reparsed = TxtRecord::default();
        for (key, value) in entries {
            reparsed.insert(&key, &value);
        }
        assert_eq!(reparsed, record);
    }

    #[test]
    fn unknown_keys_do_not_clear_known_ones() {
        let mut record = TxtRecord::default();
        record.insert(TXT_KEY_MEDIUM_TYPE, "256");
        record.insert("SomethingElse", "1");
        assert_eq!(record.medium_type, Some(256));
    }

    #[test]
    fn computer_advert_with_account_round_trips_00_41_0e_layout() {
        let did = crate::did::DidShort::parse("0F1E2D3C").unwrap();
        let advert = ComputerAdvert::with_account(did, [0xA1, 0xB2], "MiConnectLite Test", 60_868);
        let bytes = advert.rebadge(did, "MiConnectLite Test");
        assert_eq!(
            &bytes[..3],
            &[0x00, 0x41, crate::platform::lyra_device_type()]
        );
        assert_eq!(&bytes[3..7], &[0x0F, 0x1E, 0x2D, 0x3C]);
        assert_eq!(&bytes[7..9], &[0xA1, 0xB2]);
        assert_eq!(
            Advert::from_bytes(bytes.clone()).unwrap().link_port(),
            Some(60_868)
        );

        let parsed = ComputerAdvert::parse(&bytes).expect("parses 00 41 0e");
        assert_eq!(parsed, advert);
        assert_eq!(parsed.name, "MiConnectLite Test");
        assert_eq!(Advert::from_bytes(bytes).unwrap().link_port(), Some(60_868));
    }

    #[test]
    fn other_pc_advert_round_trips_with_the_windows_device_type() {
        let did = crate::did::DidShort::parse("0F1E2D3C").unwrap();
        let mut advert = ComputerAdvert::without_account(did, "Windows Laptop", 60_868);
        advert.device_type = TYPE_OTHER_PC;
        let raw = advert.rebadge(did, "Windows Laptop");
        assert_eq!(&raw[..3], &[0x00, 0x40, 0x15]);
        let parsed = ComputerAdvert::parse(&raw).expect("parses OtherPc advert");
        assert_eq!(parsed.device_type, TYPE_OTHER_PC);
        assert_eq!(parsed.name, "Windows Laptop");
        assert_eq!(Advert::from_bytes(raw).unwrap().link_port(), Some(60_868));

        // The signed-in (`00 41 15`) shape keeps the account hash after the did.
        advert.account_hash = Some([0xA1, 0xB2]);
        let raw = advert.rebadge(did, "Windows Laptop");
        assert_eq!(&raw[..3], &[0x00, 0x41, TYPE_OTHER_PC]);
        assert_eq!(&raw[7..9], &[0xA1, 0xB2]);
        let parsed = ComputerAdvert::parse(&raw).expect("parses signed-in OtherPc advert");
        assert_eq!(parsed.device_type, TYPE_OTHER_PC);
        assert_eq!(parsed.account_hash, Some([0xA1, 0xB2]));

        // Rebadging keeps the declared type instead of forcing the local platform.
        let rebadged = parsed.rebadge(did, "renamed");
        assert_eq!(rebadged[2], TYPE_OTHER_PC);
    }

    #[test]
    fn computer_advert_builder_uses_the_platform_device_type() {
        let did = crate::did::DidShort::parse("0F1E2D3C").unwrap();
        let advert = ComputerAdvert::without_account(did, "host", 1);
        assert_eq!(advert.device_type, crate::platform::lyra_device_type());
        let raw = advert.rebadge(did, "host");
        assert_eq!(raw[2], crate::platform::lyra_device_type());
        let mut unknown = raw.clone();
        unknown[2] = 0x0b;
        assert!(ComputerAdvert::parse(&unknown).is_err());
    }

    #[test]
    fn a_computer_advert_with_a_different_tail_still_parses() {
        // A different 0x00 length, an unknown record and a name followed by a
        // trailing record: the tail must be walked, not sliced at a fixed size.
        let mut raw = vec![0x00, 0x40, TYPE_COMPUTER, 1, 2, 3, 4];
        raw.extend_from_slice(&[0x00, 0x02, 0xaa, 0xbb]);
        raw.extend_from_slice(&[0x0a, 0x03, 0x01, 0x94, 0xff]);
        raw.extend_from_slice(&[0x7e, 0x01, 0x00]);
        raw.extend_from_slice(&[0x02, 0x06]);
        raw.extend_from_slice("电脑".as_bytes());
        raw.extend_from_slice(&[0x23, 0x00]);
        let advert = ComputerAdvert::parse(&raw).expect("parses");
        assert_eq!(advert.name, "电脑");
        assert_eq!(
            Advert::from_bytes(raw.clone()).unwrap().link_port(),
            Some(0x94ff)
        );

        let rebadged = advert.rebadge(advert.did, "mcl");
        let back = ComputerAdvert::parse(&rebadged).expect("parses");
        assert_eq!(back.name, "mcl");
        assert!(back.tail.ends_with(&[0x23, 0x00]));

        let mut patched = advert.clone();
        patched.set_link_port(1).unwrap();
        let port_record = patched
            .tail
            .windows(2)
            .position(|window| window == b"\x0a\x03")
            .expect("port record");
        assert_eq!(
            &patched.tail[port_record..port_record + 5],
            &[0x0a, 0x03, 0x01, 0x00, 0x01]
        );

        let mut truncated = raw.clone();
        truncated.pop();
        assert!(ComputerAdvert::parse(&truncated).is_err());

        let parsed = Advert::from_bytes(raw).unwrap();
        assert_eq!(parsed.computer_device_type(), Some(TYPE_COMPUTER));
        let phone = Advert::synthetic(
            crate::did::DidShort::parse("1A2B3C4D").unwrap(),
            [0x12, 0x34],
            "Xiaomi 15",
            37_977,
        );
        assert_eq!(phone.computer_device_type(), None);
    }
}
