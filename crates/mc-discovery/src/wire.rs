//! Building and reading the DNS messages lyra exchanges over multicast.
//!
//! Only the subset lyra uses is covered: `PTR` for "who publishes this service
//! type", `SRV` for "which host and port", `TXT` for the five metadata entries,
//! and `A`/`AAAA` for addresses. Names compare case-insensitively because DNS
//! names are.

use std::net::Ipv4Addr;
use std::str::FromStr;

use hickory_proto::op::{Message, Query};
use hickory_proto::rr::rdata::{PTR, SRV, TXT};
use hickory_proto::rr::{Name, RData, Record, RecordType};
use mc_proto::did::DidShort;
use mc_proto::discovery::{SERVICE_TYPE, TxtRecord};

/// Time a record may be cached, in seconds. mDNS would normally use 4500; lyra
/// services appear and disappear with the share sheet, so records are treated as
/// short-lived anyway.
pub const RECORD_TTL: u32 = 120;

/// Something found in a DNS message that the browser cares about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// A peer publishes the lyra service type.
    Service {
        /// The instance name, e.g. `1A2B3C4D._lyra-mdns._udp.local.`
        instance: String,
    },
    /// A peer answered with its host and port.
    Target {
        /// The instance name.
        instance: String,
        /// Host name the instance points at.
        host: String,
        /// Port advertised in the SRV record.
        port: u16,
    },
    /// A peer answered with its TXT metadata.
    Txt {
        /// The instance name.
        instance: String,
        /// The decoded metadata.
        txt: TxtRecord,
    },
    /// A host name resolved to an IPv4 address.
    Address {
        /// Host name.
        host: String,
        /// The address.
        address: Ipv4Addr,
    },
}

/// Builds a query message for `name`/`record_type`.
///
/// The id is zero and recursion is not requested, which is what mDNS requires.
#[must_use]
pub fn query(name: &Name, record_type: RecordType) -> Message {
    let mut message = Message::query();
    message.metadata.id = 0;
    message.add_query(Query::query(name.clone(), record_type));
    message
}

/// Builds a query message with the mDNS unicast-response bit (`QU`) set.
///
/// `HyperOS` `lyra-mdns-core` answers unicast-response queries sent from an
/// ephemeral source port directly back to that port.
#[must_use]
pub fn unicast_query(name: &Name, record_type: RecordType) -> Message {
    let mut message = Message::query();
    message.metadata.id = 0;
    let mut q = Query::query(name.clone(), record_type);
    q.set_mdns_unicast_response(true);
    message.add_query(q);
    message
}

/// Builds an "any record" query, used to pull SRV, TXT and A in one round trip.
#[must_use]
pub fn any_query(name: &Name) -> Message {
    query(name, RecordType::ANY)
}

/// The service-type name, `_lyra-mdns._udp.local.`.
#[must_use]
pub fn service_name() -> Name {
    // The constant is a valid DNS name; this cannot fail.
    Name::from_str(SERVICE_TYPE).unwrap_or_else(|_| Name::root())
}

/// Extracts everything the browser understands from a response message.
///
/// Answers and additionals are both walked, because a responder may place the
/// SRV/TXT/A records it volunteered into the additional section. In practice lyra
/// puts the `PTR` in the answer section and everything else in additionals.
#[must_use]
pub fn read(message: &Message) -> Vec<Found> {
    let mut found = Vec::new();
    let service = normalise(&service_name());
    for record in message.answers.iter().chain(&message.additionals) {
        let owner = normalise(&record.name);
        match &record.data {
            RData::PTR(target) => {
                if owner == service {
                    found.push(Found::Service {
                        instance: normalise(&target.0),
                    });
                }
            }
            RData::SRV(srv) => found.push(Found::Target {
                instance: owner,
                host: normalise(&srv.target),
                port: srv.port,
            }),
            RData::TXT(txt) => {
                let parsed = txt_from_record(txt);
                if parsed != TxtRecord::default() {
                    found.push(Found::Txt {
                        instance: owner,
                        txt: parsed,
                    });
                }
            }
            RData::A(a) => found.push(Found::Address {
                host: owner,
                address: a.0,
            }),
            _ => {}
        }
    }
    found
}

/// Folds a TXT record's `key=value` entries into a [`TxtRecord`].
fn txt_from_record(txt: &TXT) -> TxtRecord {
    let mut record = TxtRecord::default();
    for entry in &txt.txt_data {
        let Some(separator) = entry.iter().position(|byte| *byte == b'=') else {
            continue;
        };
        let (key, value) = entry.split_at(separator);
        let Ok(key) = std::str::from_utf8(key) else {
            continue;
        };
        let Ok(value) = std::str::from_utf8(&value[1..]) else {
            continue;
        };
        record.insert(key, value);
    }
    record
}

/// Builds the TXT record carrying the metadata entries.
#[must_use]
pub fn txt_record(name: Name, txt: &TxtRecord, ttl: u32) -> Record {
    let owned: Vec<String> = txt
        .entries()
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    // hickory 0.26 deprecates both TXT constructors while shipping no
    // replacement (try_new/try_from arrive in a later release); silence the
    // lint until the dependency upgrade provides one.
    #[allow(deprecated)]
    let txt = TXT::new(owned);
    Record::from_rdata(name, ttl, RData::TXT(txt))
}

/// Builds the PTR record that says "this instance publishes the lyra service".
#[must_use]
pub fn ptr_record(instance: Name, ttl: u32) -> Record {
    Record::from_rdata(service_name(), ttl, RData::PTR(PTR(instance)))
}

/// Builds the SRV record that ties an instance to a host and port.
#[must_use]
pub fn srv_record(instance: Name, host: Name, port: u16, ttl: u32) -> Record {
    Record::from_rdata(instance, ttl, RData::SRV(SRV::new(0, 0, port, host)))
}

/// Builds the A record for a host.
#[must_use]
pub fn a_record(host: Name, address: Ipv4Addr, ttl: u32) -> Record {
    Record::from_rdata(host, ttl, RData::A(hickory_proto::rr::rdata::A(address)))
}

/// Parses an instance name back into the device id it encodes.
///
/// Returns [`None`] for names that are not of the form
/// `<did>._lyra-mdns._udp.local.`
#[must_use]
pub fn did_from_instance(instance: &str) -> Option<DidShort> {
    // DNS names may or may not carry the root dot depending on where they came
    // from, and instance names are usually lowercased because comparison is
    // case-insensitive while the id itself is uppercase hex.
    let trimmed = instance.strip_suffix('.').unwrap_or(instance);
    let (label, rest) = trimmed.split_once('.')?;
    if !rest.eq_ignore_ascii_case(SERVICE_TYPE) {
        return None;
    }
    DidShort::parse(&label.to_ascii_uppercase()).ok()
}

/// Lowercases a name and drops the trailing dot so labels compare cleanly.
#[must_use]
pub fn normalise(name: &Name) -> String {
    let text = name.to_utf8();
    text.strip_suffix('.').unwrap_or(&text).to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_proto::op::{MessageType, OpCode};
    use mc_proto::discovery::{
        TXT_KEY_APP_DATA, TXT_KEY_CAPABILITY_HASH, TXT_KEY_DEBUG_INFO, TXT_KEY_MEDIUM_TYPE,
        TXT_KEY_TIMESTAMP,
    };

    /// A complete response captured from the phone, byte for byte.
    const CAPTURED_RESPONSE: &str = concat!(
        "0000840000000001000000040a5f6c7972612d6d646e73045f756470056c6f63616c00000c00010000007800",
        "0b083141324233433444c00cc02d002180010000007800110000000014e9083141324233433444c01cc02d00",
        "1080010000007800cb44417070446174613d416b4542476973385461477941416a5a50376473417745444767",
        "6f4441597758415145674977416a4170533441676c596157467662576b674f546b3d0e4d656469756d547970",
        "653d3235360543483d36345f4465627567496e666f3d7b6d73673a68656c6c6f2c2069666e616d653a776c61",
        "6e302c2076343a3139322e24292b2e242e362c2076363a323430393a2b3b28293a26252a243a293c29233a3f",
        "3b27403a28243d2a3a402a3d253a386331657d1054533d31373935313738383137363435c04a000180010000",
        "00780004c0a80106c04a001c800100000078001024098a5632716b60ea4f51c7f7c28c1e",
    );

    #[test]
    fn parses_the_literal_captured_packet() {
        use mc_proto::did::DidShort;
        let bytes = (0..CAPTURED_RESPONSE.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&CAPTURED_RESPONSE[i..i + 2], 16).expect("hex"))
            .collect::<Vec<u8>>();
        let message = Message::from_vec(&bytes).expect("decode captured packet");
        let found = read(&message);

        let instance = found
            .iter()
            .find_map(|item| match item {
                Found::Service { instance } => Some(instance.clone()),
                _ => None,
            })
            .expect("ptr");
        assert_eq!(instance, "1a2b3c4d._lyra-mdns._udp.local");
        assert_eq!(
            did_from_instance(&instance).expect("did"),
            DidShort::parse("1A2B3C4D").unwrap()
        );

        let txt = found
            .iter()
            .find_map(|item| match item {
                Found::Txt { txt, .. } => Some(txt.clone()),
                _ => None,
            })
            .expect("txt");
        assert_eq!(txt.medium_type, Some(256));
        assert_eq!(txt.capability_hash, Some(64));
        let advert = txt.advert.as_ref().expect("appdata");
        assert_eq!(advert.device_id().to_text(), "1A2B3C4D");
        assert_eq!(advert.account_hash(), [0xA1, 0xB2]);
        assert_eq!(advert.model_name(), Some("Xiaomi 99"));

        assert!(
            found
                .iter()
                .any(|item| matches!(item, Found::Address { address, .. }
            if *address == Ipv4Addr::new(192, 168, 1, 6)))
        );
        assert!(
            found
                .iter()
                .any(|item| matches!(item, Found::Target { port, .. } if *port == 5353))
        );
    }

    /// Captured verbatim from the phone on this network.
    const SAMPLE_B64: &str = "AkEBGis8TaGyAAjZP7dsAwEDGgoDAYwXAQEgIwAjApS4AglYaWFvbWkgOTk=";

    fn instance_name() -> Name {
        Name::from_str("1A2B3C4D._lyra-mdns._udp.local.").unwrap()
    }

    fn response() -> Message {
        Message::new(0, MessageType::Response, OpCode::Query)
    }

    fn sample_txt() -> TxtRecord {
        let mut record = TxtRecord::default();
        record.insert(TXT_KEY_APP_DATA, SAMPLE_B64);
        record.insert(TXT_KEY_MEDIUM_TYPE, "256");
        record.insert(TXT_KEY_CAPABILITY_HASH, "64");
        record.insert(TXT_KEY_DEBUG_INFO, "{msg:hello, ifname:wlan0}");
        record.insert(TXT_KEY_TIMESTAMP, "1795178817645");
        record
    }

    #[test]
    fn service_name_matches_the_vendor_constant() {
        assert_eq!(service_name().to_utf8(), SERVICE_TYPE);
    }

    #[test]
    fn queries_are_mdns_shaped() {
        let message = any_query(&instance_name());
        assert_eq!(message.metadata.id, 0);
        assert_eq!(message.metadata.message_type, MessageType::Query);
        assert_eq!(message.queries.len(), 1);
        assert_eq!(message.queries[0].query_type(), RecordType::ANY);
        assert!(!message.queries[0].mdns_unicast_response());
    }

    #[test]
    fn unicast_queries_set_the_qu_bit() {
        let message = unicast_query(&service_name(), RecordType::PTR);
        assert_eq!(message.metadata.id, 0);
        assert_eq!(message.queries.len(), 1);
        assert_eq!(message.queries[0].query_type(), RecordType::PTR);
        assert!(message.queries[0].mdns_unicast_response());
    }

    #[test]
    fn queries_survive_a_wire_round_trip() {
        let message = query(&service_name(), RecordType::PTR);
        let bytes = message.to_vec().expect("encode");
        let decoded = Message::from_vec(&bytes).expect("decode");
        assert_eq!(decoded.queries[0].query_type(), RecordType::PTR);
        assert_eq!(
            normalise(decoded.queries[0].name()),
            normalise(&service_name())
        );
    }

    #[test]
    fn reads_the_captured_phone_response() {
        let instance = instance_name();
        let host = Name::from_str("1A2B3C4D.local.").unwrap();
        let mut message = response();
        message.add_answer(ptr_record(instance.clone(), RECORD_TTL));
        message.add_additional(srv_record(instance.clone(), host.clone(), 5353, RECORD_TTL));
        message.add_additional(txt_record(instance.clone(), &sample_txt(), RECORD_TTL));
        message.add_additional(a_record(
            host.clone(),
            Ipv4Addr::new(192, 168, 1, 6),
            RECORD_TTL,
        ));

        let found = read(&message);
        assert!(found
            .iter()
            .any(|item| matches!(item, Found::Service { instance } if instance == "1a2b3c4d._lyra-mdns._udp.local")));

        let target = found
            .iter()
            .find_map(|item| match item {
                Found::Target { host, port, .. } => Some((host.clone(), *port)),
                _ => None,
            })
            .expect("srv");
        assert_eq!(target, ("1a2b3c4d.local".to_owned(), 5353));

        let txt = found
            .iter()
            .find_map(|item| match item {
                Found::Txt { txt, .. } => Some(txt),
                _ => None,
            })
            .expect("txt");
        assert_eq!(txt.medium_type, Some(256));
        assert_eq!(txt.capability_hash, Some(64));
        let advert = txt.advert.as_ref().expect("appdata");
        assert_eq!(advert.device_id().to_text(), "1A2B3C4D");
        assert_eq!(advert.model_name(), Some("Xiaomi 99"));

        assert!(found.iter().any(
            |item| matches!(item, Found::Address { address, .. } if *address == Ipv4Addr::new(192, 168, 1, 6))
        ));
    }

    #[test]
    fn a_malformed_appdata_is_kept_with_its_error_instead_of_vanishing() {
        let mut raw = vec![0x02, 0x41, 0x01, 0x11, 0x22, 0x33, 0x44, 0xa1, 0xb2];
        raw.extend_from_slice(&[0x00, 0x05, 0x19, 0x2f, 0x17, 0x0b, 0x03]);
        raw.extend_from_slice(&[0x0a, 0x03, 0x01, 0x94, 0x59]);
        raw.extend_from_slice(&[0x01, 0x01, 0x80]);
        raw.extend_from_slice(&[0x02, 0x12]);
        raw.extend_from_slice(b"Xiaomi 13 Test Box");
        raw.extend_from_slice(&[0x25, 0x01, 0x04, 0x25, 0x01, 0x01]);
        raw[10] = 0xff;
        let encoded = mc_proto::discovery::encode_appdata(&raw);
        let mut record = TxtRecord::default();
        record.insert(TXT_KEY_APP_DATA, &encoded);
        assert!(record.advert.is_none());
        assert_eq!(
            record.advert_error,
            Some(mc_proto::discovery::AdvertError::Tlv(
                mc_proto::discovery::TlvError::Truncated
            ))
        );
        assert_ne!(record, TxtRecord::default());
    }

    #[test]
    fn a_phone_advert_with_a_short_leading_record_parses_its_live_port_and_name() {
        let mut raw = vec![0x02, 0x41, 0x01, 0x11, 0x22, 0x33, 0x44, 0xa1, 0xb2];
        raw.extend_from_slice(&[0x00, 0x05, 0x19, 0x2f, 0x17, 0x0b, 0x03]);
        raw.extend_from_slice(&[0x0a, 0x03, 0x01, 0x94, 0x59]);
        raw.extend_from_slice(&[0x01, 0x01, 0x80]);
        let name = "小米13手机测试";
        raw.extend_from_slice(&[0x02, 0x14]);
        raw.extend_from_slice(name.as_bytes());
        raw.extend_from_slice(&[0x25, 0x01, 0x04, 0x25, 0x01, 0x01]);
        let advert = mc_proto::discovery::Advert::from_bytes(raw).expect("decodes");
        assert_eq!(advert.link_port(), Some(37_977));
        assert_eq!(advert.model_name(), Some(name));
        assert_eq!(advert.as_bytes().len(), 52);
    }

    #[test]
    fn txt_records_round_trip_through_the_wire() {
        let mut message = response();
        message.add_answer(txt_record(instance_name(), &sample_txt(), RECORD_TTL));
        let bytes = message.to_vec().expect("encode");
        let decoded = Message::from_vec(&bytes).expect("decode");
        let parsed = read(&decoded)
            .into_iter()
            .find_map(|item| match item {
                Found::Txt { txt, .. } => Some(txt),
                _ => None,
            })
            .expect("txt");
        assert_eq!(parsed, sample_txt());
    }

    #[test]
    fn ignores_txt_records_without_known_keys() {
        let txt = TXT::try_new([b"other=value".as_slice()].into_iter()).expect("valid TXT");
        assert_eq!(txt_from_record(&txt), TxtRecord::default());
    }

    #[test]
    fn instance_names_decode_back_to_device_ids() {
        let did = did_from_instance("1A2B3C4D._lyra-mdns._udp.local.").expect("decodes");
        assert_eq!(did.to_text(), "1A2B3C4D");
        // After normalisation the name is lowercase; the id must still decode.
        let lower = did_from_instance("1a2b3c4d._lyra-mdns._udp.local").expect("decodes lowercase");
        assert_eq!(lower.to_text(), "1A2B3C4D");
        assert!(did_from_instance("not-a-did._lyra-mdns._udp.local.").is_none());
        assert!(did_from_instance("1A2B3C4D._other._udp.local.").is_none());
    }
}
