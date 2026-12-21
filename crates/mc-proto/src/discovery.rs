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
/// The byte layout is only partly understood. What has been confirmed against
/// the same device's other records:
///
/// | offset | meaning | notes |
/// | ------ | ------- | ----- |
/// | 3..7   | device id, big-endian | equals the mDNS instance label |
/// | 7..9   | account hash | matches the peer's `uid_hash` |
///
/// The trailing bytes end in a length-prefixed model name. Everything else is
/// kept as raw bytes rather than guessed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advert {
    raw: Vec<u8>,
}

/// Where the device id sits inside the advert.
const ADVERT_DID_RANGE: std::ops::Range<usize> = 3..7;

/// Where the two-byte account hash sits inside the advert.
const ADVERT_ACCOUNT_HASH_RANGE: std::ops::Range<usize> = 7..9;

/// Longest model name the trailing-field heuristic will accept.
const MAX_MODEL_NAME: usize = 32;

/// Something that went wrong decoding an advert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdvertError {
    /// The payload was too short to contain the fields that are known.
    #[error("advert is {0} bytes, too short to decode")]
    TooShort(usize),
    /// The base64 text was not valid.
    #[error("advert is not valid base64")]
    Base64,
}

/// Offset of the link port inside an advert.
pub const LINK_PORT_OFFSET: usize = 0x16;

/// Framing the phone uses at the head of its advert.
pub const PHONE_MAGIC: [u8; 3] = [0x02, 0x41, 0x01];

/// Devices of this type describe themselves as tablets (`TYPE_PAD`).
pub const TYPE_PAD: u8 = 2;

/// Devices of this type describe themselves as computers.
pub const TYPE_COMPUTER: u8 = 14;

/// Devices of this type describe themselves as other PCs (`isOtherPc()`).
///
/// The phone renders this type with its built-in `ic_windows_pc` icon, so
/// Windows builds advertise it instead of [`TYPE_COMPUTER`] (`MacBook`).
pub const TYPE_OTHER_PC: u8 = 21;

/// A computer's advert, which is a different shape from a phone's.
///
/// Captured from the vendor app on this machine:
///
/// ```text
/// 00 40        version bytes
/// 0e           device type, 14 for a computer
/// 02 f7 2d 77  device id
/// 00 08        reserved
/// <17 bytes>   capabilities, including the link port at offsets 20..22
/// 17           name length
/// "…"          device name, UTF-8
/// ```
///
/// The phone's advert begins `02 41 01` and carries a different tail, so a parser that
/// knows only one shape silently sees nothing for the other — which is exactly what
/// happened here: a discovery run against this Mac's own advert returned no devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerAdvert {
    /// Device type byte; 14 for a `MacBook` and 21 for another PC such as Windows.
    pub device_type: u8,
    /// Device id.
    pub did: crate::did::DidShort,
    /// Optional two-byte account hash (`00 41 0e` when present, `00 40 0e` when absent).
    pub account_hash: Option<[u8; 2]>,
    /// The capability block, kept verbatim.
    pub capabilities: Vec<u8>,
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
}

impl ComputerAdvert {
    /// Bytes before the capability block for the accountless `00 40 0e` layout.
    pub const HEAD_LEN: usize = 9;
    /// Bytes before the capability block for the signed-in `00 41 0e` layout.
    pub const ACCOUNT_HEAD_LEN: usize = 11;
    const LINK_PORT_IN_CAPABILITIES: std::ops::Range<usize> = 11..13;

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
        let mut capabilities = vec![
            0xd9, 0x25, 0x37, 0x01, 0x03, 0x00, 0x02, 0x00, 0x0a, 0x03, 0x01, 0, 0, 0x01, 0x01,
            0x80, 0x02,
        ];
        capabilities[Self::LINK_PORT_IN_CAPABILITIES].copy_from_slice(&link_port.to_be_bytes());
        Self {
            device_type: crate::platform::lyra_device_type(),
            did,
            account_hash,
            capabilities,
            name: name.to_owned(),
        }
    }

    /// Parses a computer advert (`00 40 <type>` or `00 41 <type>`), where
    /// `<type>` is either [`TYPE_COMPUTER`] or [`TYPE_OTHER_PC`].
    pub fn parse(bytes: &[u8]) -> Result<Self, ComputerAdvertError> {
        let (Some(&version), Some(&flag), Some(&device_type)) =
            (bytes.first(), bytes.get(1), bytes.get(2))
        else {
            return Err(ComputerAdvertError::NotComputer);
        };
        if version != 0x00 || !matches!(device_type, TYPE_COMPUTER | TYPE_OTHER_PC) {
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
        let name_len = usize::from(
            *bytes
                .get(head_len + 17)
                .ok_or(ComputerAdvertError::Truncated)?,
        );
        let name_start = head_len + 18;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|end| *end <= bytes.len())
            .ok_or(ComputerAdvertError::Truncated)?;
        let mut did_bytes = [0_u8; 4];
        did_bytes.copy_from_slice(&bytes[3..7]);
        Ok(Self {
            device_type,
            did: crate::did::DidShort::from_bytes(did_bytes),
            account_hash,
            capabilities: bytes[head_len..head_len + 17].to_vec(),
            name: String::from_utf8_lossy(&bytes[name_start..name_end]).into_owned(),
        })
    }

    /// Updates the KCP listener port in the computer's capability block.
    pub fn set_link_port(&mut self, port: u16) -> Result<(), ComputerAdvertError> {
        self.capabilities
            .get_mut(Self::LINK_PORT_IN_CAPABILITIES)
            .ok_or(ComputerAdvertError::Truncated)?
            .copy_from_slice(&port.to_be_bytes());
        Ok(())
    }

    /// Re-emits the advert for another device, preserving the supplied capabilities
    /// and account hash (if any).
    #[must_use]
    pub fn rebadge(&self, did: crate::did::DidShort, name: &str) -> Vec<u8> {
        let raw_name = name.as_bytes();
        let mut keep = raw_name.len().min(u8::MAX as usize);
        while !name.is_char_boundary(keep) {
            keep -= 1;
        }
        let head_len = if self.account_hash.is_some() {
            Self::ACCOUNT_HEAD_LEN
        } else {
            Self::HEAD_LEN
        };
        let mut out = Vec::with_capacity(head_len + 17 + 1 + keep);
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
        out.push(0x00);
        out.push(0x08);
        out.extend_from_slice(&self.capabilities);
        out.push(u8::try_from(keep).unwrap_or(u8::MAX));
        out.extend_from_slice(&raw_name[..keep]);
        out
    }

    /// Renders as base64, the form a `TXT` record carries.
    #[must_use]
    pub fn to_base64(&self, did: crate::did::DidShort, name: &str) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(self.rebadge(did, name))
    }
}

impl Advert {
    /// Wraps raw advert bytes.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, AdvertError> {
        if bytes.len() < ADVERT_ACCOUNT_HASH_RANGE.end {
            return Err(AdvertError::TooShort(bytes.len()));
        }
        Ok(Self { raw: bytes })
    }

    /// Decodes the base64 text found in the `AppData` TXT value.
    pub fn from_base64(text: &str) -> Result<Self, AdvertError> {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .map_err(|_| AdvertError::Base64)?;
        Self::from_bytes(bytes)
    }

    /// Builds a structurally valid advert for testing.
    ///
    /// The framing and the fields that are understood are filled in; every byte
    /// that has not been decoded is left zero. This is enough to exercise a
    /// browser, but **whether a real phone accepts it is unverified** — the
    /// undecoded bytes are almost certainly capability and service bits.
    #[must_use]
    pub fn synthetic(
        did: crate::did::DidShort,
        account_hash: [u8; 2],
        model: &str,
        link_port: u16,
    ) -> Self {
        let model = model.as_bytes();
        let model = &model[..model.len().min(MAX_MODEL_NAME)];
        let mut raw = vec![0_u8; ADVERT_ACCOUNT_HASH_RANGE.end];
        // Framing observed at the head of every captured advert.
        raw[0] = 0x02;
        raw[1] = 0x41;
        raw[2] = 0x01;
        raw[ADVERT_DID_RANGE].copy_from_slice(did.as_bytes());
        raw[ADVERT_ACCOUNT_HASH_RANGE].copy_from_slice(&account_hash);
        // Pad up to the link port so the advertised port lands at the offset the
        // captures put it at.
        raw.resize(LINK_PORT_OFFSET, 0);
        raw.extend_from_slice(&link_port.to_be_bytes());
        // Trailing length-prefixed model name, as observed.
        raw.push(0x02);
        raw.push(u8::try_from(model.len()).unwrap_or(0));
        raw.extend_from_slice(model);
        Self { raw }
    }

    /// Re-badges this advert for another device.
    ///
    /// The capability bytes cannot be synthesised yet, so the honest way to
    /// announce a different device is to start from an advert that a real peer
    /// accepted and replace only the fields that are understood: the device id,
    /// the account hash and the trailing model name.
    #[must_use]
    pub fn rebadge(&self, did: crate::did::DidShort, account_hash: [u8; 2], model: &str) -> Self {
        let model = model.as_bytes();
        let model = &model[..model.len().min(MAX_MODEL_NAME)];
        // Everything up to the old trailing model block is carried over; only the
        // understood fields are replaced.
        let keep = self.model_tail_start();
        let mut raw = self.raw[..keep].to_vec();
        raw[ADVERT_DID_RANGE].copy_from_slice(did.as_bytes());
        raw[ADVERT_ACCOUNT_HASH_RANGE].copy_from_slice(&account_hash);
        raw.push(0x02);
        // The length byte cannot exceed the model name limit.
        raw.push(u8::try_from(model.len()).unwrap_or(0));
        raw.extend_from_slice(model);
        if let Some((offset, old)) = self.model_field() {
            raw.extend_from_slice(&self.raw[offset + 2 + old.len()..]);
        }
        Self { raw }
    }

    /// `HyperOS` may append more attributes after the UTF-8 device name.
    /// Find its tag and length, never infer the boundary from printable bytes.
    fn model_field(&self) -> Option<(usize, &str)> {
        let raw = &self.raw;
        let start = self.port_offset().saturating_add(2).min(raw.len());
        // A computer advert has a fixed block and a single length byte.
        if raw[0] == 0 && matches!(raw[1], 0x40 | 0x41) {
            let len_at = if raw[1] == 0x41 { 11 } else { 9 } + 17;
            let name = raw.get(len_at + 1..)?;
            if name.len() == usize::from(*raw.get(len_at)?) {
                return Self::valid_name(name).map(|s| (len_at - 1, s));
            }
        }
        let decode = |i: usize| {
            if raw.get(i) != Some(&2) {
                return None;
            }
            let len = usize::from(*raw.get(i + 1)?);
            Self::valid_name(raw.get(i + 2..i + 2 + len)?).map(|name| (i, name))
        };
        // 23 02 <two bytes> 02 <length> <name> [extra fields].
        for (offset, field) in raw[start..].windows(5).enumerate() {
            if field.starts_with(&[0x23, 2]) && field[4] == 2 {
                return decode(start + offset + 4);
            }
        }
        // Legacy adverts and synthetic frames end at the name.
        (ADVERT_ACCOUNT_HASH_RANGE.end..raw.len())
            .find_map(|i| decode(i).filter(|(_, name)| i + 2 + name.len() == raw.len()))
    }

    fn valid_name(bytes: &[u8]) -> Option<&str> {
        let value = std::str::from_utf8(bytes).ok()?;
        (!value.trim().is_empty() && !value.chars().any(char::is_control)).then_some(value)
    }

    fn model_tail_start(&self) -> usize {
        self.model_field()
            .map_or(self.raw.len(), |(offset, _)| offset)
    }

    /// The raw bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.raw
    }

    fn port_offset(&self) -> usize {
        if self.raw.starts_with(&[0x00, 0x40, TYPE_COMPUTER]) {
            return ComputerAdvert::HEAD_LEN + ComputerAdvert::LINK_PORT_IN_CAPABILITIES.start;
        }
        // The first capability block varies in length by HyperOS version.
        if let Some(&len) = self.raw.get(10) {
            let field = 11 + usize::from(len);
            if self.raw.get(field..field + 3) == Some(&[0x0a, 3, 1]) {
                return field + 3;
            }
        }
        LINK_PORT_OFFSET
    }

    /// KCP listener port following the variable-length capability block.
    #[must_use]
    pub fn link_port(&self) -> Option<u16> {
        let offset = self.port_offset();
        let bytes = self.raw.get(offset..offset + 2)?;
        let port = u16::from_be_bytes([bytes[0], bytes[1]]);
        // Port 0 is not something a peer listens on; treat it as absent.
        (port != 0).then_some(port)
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

    /// Model or owner-defined name from a length-delimited UTF-8 attribute.
    #[must_use]
    pub fn model_name(&self) -> Option<&str> {
        self.model_field().map(|(_, name)| name)
    }
}

/// A complete set of TXT values published for one instance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TxtRecord {
    /// The decoded `AppData` advert, when it is the phone's shape.
    pub advert: Option<Advert>,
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
                if let Ok(advert) = Advert::from_base64(value) {
                    self.advert = Some(advert);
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
        assert_eq!(
            &raw[9..26],
            &[
                0xd9, 0x25, 0x37, 0x01, 0x03, 0x00, 0x02, 0x00, 0x0a, 0x03, 0x01, 0xda, 0xf2, 0x01,
                0x01, 0x80, 0x02,
            ]
        );
        assert_eq!(ComputerAdvert::parse(&raw).unwrap().name, &name[..253]);
    }

    #[test]
    fn a_computer_advert_parses_and_rebadges() {
        // Shape taken from a captured computer advert, with the name replaced.
        let mut raw = vec![
            0x00,
            0x40,
            TYPE_COMPUTER,
            0x0F,
            0x1E,
            0x2D,
            0x3C,
            0x00,
            0x08,
        ];
        raw.extend_from_slice(&[0xD9, 0x25, 0x37, 0x01, 0x03, 0x00, 0x02, 0x00, 0x0A, 0x03]);
        raw.extend_from_slice(&[0x01, 0xDA, 0xF2, 0x01, 0x01, 0x80, 0x02]);
        let name = "Test Laptop";
        raw.push(u8::try_from(name.len()).unwrap());
        raw.extend_from_slice(name.as_bytes());

        let advert = ComputerAdvert::parse(&raw).expect("parses");
        assert_eq!(advert.device_type, TYPE_COMPUTER);
        assert_eq!(advert.did.to_text(), "0F1E2D3C");
        assert_eq!(advert.name, name);
        assert_eq!(advert.capabilities.len(), 17);

        let other = crate::did::DidShort::parse("1A2B3C4D").expect("did");
        let rebadged = advert.rebadge(other, "mcl");
        let back = ComputerAdvert::parse(&rebadged).expect("parses");
        assert_eq!(back.did.to_text(), "1A2B3C4D");
        assert_eq!(back.name, "mcl");
        // The capability block is what a peer looks at, so it must survive.
        assert_eq!(back.capabilities, advert.capabilities);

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
        assert_eq!(&patched[20..22], &[0xed, 0x3b]);
        assert_eq!(&patched[7..20], &rebadged[7..20]);
        assert_eq!(&patched[22..], &rebadged[22..]);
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
        let raw = vec![
            0x00,
            0x40,
            TYPE_COMPUTER,
            0x0F,
            0x1E,
            0x2D,
            0x3C,
            0x00,
            0x08,
        ];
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
        // Exactly the bytes before the port field: nothing to read.
        let short = vec![0_u8; LINK_PORT_OFFSET];
        let advert = Advert::from_bytes(short).expect("long enough for the fixed fields");
        assert_eq!(advert.link_port(), None);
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
        let source_head_end = source.model_tail_start();
        assert_eq!(
            &rebadged.as_bytes()[ADVERT_ACCOUNT_HASH_RANGE.end..source_head_end],
            &source.as_bytes()[ADVERT_ACCOUNT_HASH_RANGE.end..source_head_end]
        );
    }

    #[test]
    fn rebadging_an_advert_without_a_model_appends_one() {
        let bare = Advert::from_bytes(vec![0x02, 0x41, 0x01, 1, 2, 3, 4, 5, 6, 7]).expect("builds");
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
        assert_eq!(u16::from_be_bytes([bytes[22], bytes[23]]), 60_868);

        let parsed = ComputerAdvert::parse(&bytes).expect("parses 00 41 0e");
        assert_eq!(parsed, advert);
        assert_eq!(
            u16::from_be_bytes([parsed.capabilities[11], parsed.capabilities[12]]),
            60_868
        );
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
        assert_eq!(
            u16::from_be_bytes([parsed.capabilities[11], parsed.capabilities[12]]),
            60_868
        );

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
}
