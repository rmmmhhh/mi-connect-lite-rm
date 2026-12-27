//! Publishing this Mac as a lyra peer.
//!
//! The responder owns one service instance, `<did>._lyra-mdns._udp.local`, and
//! answers three kinds of question:
//!
//! * `PTR _lyra-mdns._udp.local` — "does anyone publish this service type?"
//! * `SRV`/`TXT`/`ANY` for the instance — "where is it and what is its payload?"
//! * `A <did>.local` — "what address does it live at?"
//!
//! Addresses are taken from every non-loopback IPv4 interface, so a peer on
//! either of this Mac's two subnets can reach us.
//!
//! Known interoperability asymmetry: some peer responders do **not** answer
//! `PTR _lyra-mdns._udp.local`, `ANY`, or `TXT` questions for their instance,
//! with or without the unicast-response bit, when they come from `:5353`. Its
//! own browser side sends questions from an ephemeral port with the
//! unicast-response bit set, so it is
//! likely to answer only that shape. This responder answers either shape, which
//! is what a plain mDNS peer does; whether the phone accepts it is still to be
//! measured once the `appdata` payload is understood.

use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::str::FromStr;
use std::time::{Duration, Instant};

use hickory_proto::op::{Message, MessageType};
use hickory_proto::rr::{Name, RData, Record, RecordType};
use mc_proto::did::DidShort;
use mc_proto::discovery::{ADVERTISED_PORT, Advert, SERVICE_TYPE, TxtRecord};

use crate::socket::{MDNS_PORT, MdnsSocket};
use crate::wire;

/// Largest mDNS datagram this responder will read.
const READ_BUFFER: usize = 9000;

/// How often the responder repeats its unsolicited announcement.
pub const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(60);

/// Controls which LAN peers can discover this responder over mDNS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    /// Multicast announcements and answer all LAN queries.
    #[default]
    Everyone,
    /// Suppress multicast announcements, passively learn same-account peer IPs
    /// whose mDNS `AppData` carries `account_hash` (plus explicitly allowed IPs),
    /// and answer queries **unicast only** for those IPs.
    SameAccountOnly {
        /// Expected two-byte account hash (`None` when not signed in).
        account_hash: Option<[u8; 2]>,
    },
}

/// Maximum number of consecutive non-query packets drained in one [`Responder::poll`] call.
const MAX_PASSIVE_DRAIN: usize = 8;

/// A published lyra service.
#[derive(Debug)]
pub struct Responder {
    socket: MdnsSocket,
    did: DidShort,
    instance: Name,
    host: Name,
    addresses: Vec<std::net::Ipv4Addr>,
    txt: TxtRecord,
    visibility: Visibility,
    allowed_ips: HashSet<IpAddr>,
    refresh_addresses: bool,
    last_announce: Option<Instant>,
    buffer: Vec<u8>,
}

impl Responder {
    /// Publishes `did` with the given `appdata` payload.
    pub fn new(did: DidShort, txt: TxtRecord) -> io::Result<Self> {
        Self::with_timeout(did, txt, Duration::from_millis(500))
    }

    /// Publishes a device with a custom socket read timeout for shared event loops.
    pub fn with_timeout(did: DidShort, txt: TxtRecord, timeout: Duration) -> io::Result<Self> {
        let socket = MdnsSocket::bind_with_timeout(timeout)?;
        let addresses = crate::socket::local_ipv4();
        let mut responder = Self::with_socket(socket, did, txt, addresses)?;
        responder.refresh_addresses = true;
        Ok(responder)
    }

    /// Builds a responder on an existing socket. Split out so tests can avoid
    /// binding a real port.
    fn with_socket(
        socket: MdnsSocket,
        did: DidShort,
        txt: TxtRecord,
        addresses: Vec<std::net::Ipv4Addr>,
    ) -> io::Result<Self> {
        let instance = Name::from_str(&did.mdns_instance()).map_err(to_io)?;
        let host = Name::from_str(&did.mdns_hostname()).map_err(to_io)?;
        Ok(Self {
            socket,
            did,
            instance,
            host,
            addresses,
            txt,
            visibility: Visibility::Everyone,
            allowed_ips: HashSet::new(),
            refresh_addresses: false,
            last_announce: None,
            buffer: vec![0; READ_BUFFER],
        })
    }

    /// Configures whether mDNS announcements and replies go to everyone on the
    /// LAN or strictly unicast to verified same-account peer IPs.
    pub fn set_visibility(&mut self, visibility: Visibility) {
        self.visibility = visibility;
    }

    /// Adds a verified same-account peer IP to the unicast allowlist.
    ///
    /// In [`Visibility::SameAccountOnly`] mode, newly added IPs also receive an
    /// immediate directed unicast mDNS announcement so the phone discovers this
    /// computer without waiting for the next query.
    pub fn allow_peer_ip(&mut self, ip: IpAddr) {
        if self.allowed_ips.insert(ip)
            && matches!(self.visibility, Visibility::SameAccountOnly { .. })
        {
            let _ = self.unicast_records_to(ip, wire::RECORD_TTL);
        }
    }

    /// Returns whether `ip` is permitted to receive a query reply under the
    /// current [`Visibility`] policy.
    #[must_use]
    pub fn allows_query_from(&self, ip: IpAddr) -> bool {
        match self.visibility {
            Visibility::Everyone => true,
            Visibility::SameAccountOnly { .. } => self.allowed_ips.contains(&ip),
        }
    }

    /// The device id this responder publishes.
    #[must_use]
    pub fn did(&self) -> DidShort {
        self.did
    }

    /// The records this responder is authoritative for.
    #[must_use]
    pub fn records(&self) -> Vec<hickory_proto::rr::Record> {
        let mut records = vec![
            wire::ptr_record(self.instance.clone(), wire::RECORD_TTL),
            wire::srv_record(
                self.instance.clone(),
                self.host.clone(),
                ADVERTISED_PORT,
                wire::RECORD_TTL,
            ),
            wire::txt_record(self.instance.clone(), &self.txt, wire::RECORD_TTL),
        ];
        for address in &self.addresses {
            records.push(wire::a_record(
                self.host.clone(),
                *address,
                wire::RECORD_TTL,
            ));
        }
        records
    }

    /// Sends an unsolicited announcement of every record.
    pub fn announce(&mut self) -> io::Result<()> {
        if self.refresh_addresses {
            let fresh = crate::socket::local_ipv4();
            if !fresh.is_empty() {
                self.addresses = fresh;
            }
        }
        self.last_announce = Some(Instant::now());
        match self.visibility {
            Visibility::Everyone => self.multicast_records(wire::RECORD_TTL),
            Visibility::SameAccountOnly { .. } => self.unicast_records_to_allowed(wire::RECORD_TTL),
        }
    }

    /// Sends TTL-zero records and retires the advertised listener.
    pub fn withdraw(self) -> io::Result<()> {
        let result = match self.visibility {
            Visibility::Everyone => self.multicast_records(0),
            Visibility::SameAccountOnly { .. } => self.unicast_records_to_allowed(0),
        };
        // macOS can block close(2) for a second after multicast. Only the
        // socket outlives shutdown, never the responder loop or its callbacks.
        #[cfg(target_os = "macos")]
        std::thread::Builder::new()
            .name("mdns-close".into())
            .spawn(move || drop(self.socket))?;
        result
    }

    fn build_announcement_bytes(&self, ttl: u32) -> io::Result<Vec<u8>> {
        let mut message = Message::response(0, hickory_proto::op::OpCode::Query);
        message.metadata.authoritative = true;
        let records = self.records();
        for mut record in records {
            record.ttl = ttl;
            message.add_answer(record);
        }
        encode(&message)
    }

    fn multicast_records(&self, ttl: u32) -> io::Result<()> {
        self.socket
            .send_multicast(&self.build_announcement_bytes(ttl)?)?;
        Ok(())
    }

    fn unicast_records_to(&self, ip: IpAddr, ttl: u32) -> io::Result<()> {
        let bytes = self.build_announcement_bytes(ttl)?;
        self.socket
            .send_to(&bytes, SocketAddr::new(ip, MDNS_PORT))?;
        Ok(())
    }

    fn unicast_records_to_allowed(&self, ttl: u32) -> io::Result<()> {
        if self.allowed_ips.is_empty() {
            return Ok(());
        }
        let bytes = self.build_announcement_bytes(ttl)?;
        for &ip in &self.allowed_ips {
            let _ = self.socket.send_to(&bytes, SocketAddr::new(ip, MDNS_PORT));
        }
        Ok(())
    }

    /// Announces if the interval has elapsed.
    pub fn announce_if_due(&mut self) -> io::Result<bool> {
        let due = self
            .last_announce
            .is_none_or(|sent| sent.elapsed() >= ANNOUNCE_INTERVAL);
        if !due {
            return Ok(false);
        }
        self.announce()?;
        Ok(true)
    }

    /// Builds the response for a question message.
    ///
    /// Split from [`Responder::poll`] so the answer logic can be exercised
    /// without a socket.
    #[must_use]
    pub fn reply_for(&self, message: &Message) -> Message {
        let mut reply = Message::response(message.metadata.id, hickory_proto::op::OpCode::Query);
        reply.metadata.authoritative = true;

        let service = wire::normalise(&wire::service_name());
        let instance = wire::normalise(&self.instance);
        let host = wire::normalise(&self.host);

        for question in &message.queries {
            let name = wire::normalise(question.name());
            let wanted = question.query_type();
            let any = wanted == RecordType::ANY;

            if name == service && (any || wanted == RecordType::PTR) {
                for record in self.records() {
                    reply.add_answer(record);
                }
            } else if name == instance {
                for record in self.records() {
                    let record_type = record.record_type();
                    let serves = any
                        || record_type == wanted
                        // An SRV answer is only useful with the target address.
                        || (wanted == RecordType::SRV && record_type == RecordType::A);
                    if serves {
                        reply.add_answer(record);
                    }
                }
            } else if name == host && (any || wanted == RecordType::A) {
                for record in self.records() {
                    if record.record_type() == RecordType::A {
                        reply.add_answer(record);
                    }
                }
            }
        }
        reply
    }

    fn lyra_browse_reply(&self, from: SocketAddr) -> io::Result<Message> {
        let id = self.did.to_text();
        let instance = Name::from_str(&format!("{id}.{SERVICE_TYPE}.")).map_err(to_io)?;
        let host = Name::from_str(&format!("{id}.local.")).map_err(to_io)?;
        let mut reply = Message::response(0, hickory_proto::op::OpCode::Query);
        reply.metadata.authoritative = true;
        reply.add_answer(wire::ptr_record(instance.clone(), wire::RECORD_TTL));

        let mut txt = self.txt.clone();
        txt.capability_hash.get_or_insert(0);
        let addresses = route_addresses(from)?;
        if let Some((name, _)) = &addresses {
            txt.debug_info = Some(format!("{{msg:reply, ifname:{name}}}"));
        }
        let mut records = vec![
            wire::srv_record(
                instance.clone(),
                host.clone(),
                ADVERTISED_PORT,
                wire::RECORD_TTL,
            ),
            wire::txt_record(instance, &txt, wire::RECORD_TTL),
        ];
        if let Some((_, addresses)) = addresses {
            for address in addresses {
                records.push(match address {
                    IpAddr::V4(v4) => wire::a_record(host.clone(), v4, wire::RECORD_TTL),
                    IpAddr::V6(v6) => Record::from_rdata(
                        host.clone(),
                        wire::RECORD_TTL,
                        RData::AAAA(hickory_proto::rr::rdata::AAAA(v6)),
                    ),
                });
            }
        } else {
            records.extend(
                self.addresses
                    .iter()
                    .map(|ip| wire::a_record(host.clone(), *ip, wire::RECORD_TTL)),
            );
        }
        for mut record in records {
            record.mdns_cache_flush = true;
            reply.add_additional(record);
        }
        Ok(reply)
    }

    /// Reads one datagram (draining passive same-account responses first) and
    /// answers it if it is a question we can serve under the current [`Visibility`].
    ///
    /// Returns how many records were sent in reply.
    pub fn poll(&mut self) -> io::Result<usize> {
        for _ in 0..MAX_PASSIVE_DRAIN {
            let Some((length, from)) = self.socket.recv(&mut self.buffer)? else {
                return Ok(0);
            };
            let Ok(message) = Message::from_vec(&self.buffer[..length]) else {
                continue;
            };
            if message.metadata.message_type == MessageType::Response {
                if let Visibility::SameAccountOnly {
                    account_hash: Some(expected_hash),
                } = self.visibility
                {
                    let learned =
                        matching_same_account_ips(&message, from.ip(), self.did, expected_hash);
                    for ip in learned {
                        self.allow_peer_ip(ip);
                    }
                }
                continue;
            }
            if message.metadata.message_type != MessageType::Query {
                continue;
            }
            if !self.allows_query_from(from.ip()) {
                return Ok(0);
            }

            // Xiaomi's ephemeral-port QU browser expects a zero-ID mDNS response
            // with a PTR answer and the target records in the additional section.
            if from.port() != MDNS_PORT && is_lyra_browse(&message) {
                let response = self.lyra_browse_reply(from)?;
                let sent = response.answers.len() + response.additionals.len();
                self.socket.send_to(&encode(&response)?, from)?;
                return Ok(sent);
            }

            let mut reply = self.reply_for(&message);
            if reply.answers.is_empty() {
                return Ok(0);
            }
            let sent = reply.answers.len();
            let legacy = from.port() != MDNS_PORT;
            if legacy {
                format_legacy_reply(&message, &mut reply);
            }
            let bytes = encode(&reply)?;
            let unicast_only = matches!(self.visibility, Visibility::SameAccountOnly { .. });
            if unicast_only
                || legacy
                || message
                    .queries
                    .iter()
                    .all(hickory_proto::op::Query::mdns_unicast_response)
            {
                self.socket.send_to(&bytes, from)?;
            } else {
                self.socket.send_multicast(&bytes)?;
            }
            return Ok(sent);
        }
        Ok(0)
    }
}

/// Extracts peer IP addresses from an incoming mDNS `Response` whose `AppData`
/// belongs to another device under the same Xiaomi account (`expected_hash`).
fn matching_same_account_ips(
    message: &Message,
    from: IpAddr,
    local_did: DidShort,
    expected_hash: [u8; 2],
) -> Vec<IpAddr> {
    let mut matched = false;
    let mut addresses = Vec::new();
    for found in wire::read(message) {
        match found {
            wire::Found::Txt { txt, .. } => {
                if let Some(b64) = txt.appdata_base64.as_deref()
                    && let Ok(advert) = Advert::from_base64(b64)
                    && advert.device_id() != local_did
                    && advert.account_hash() == expected_hash
                {
                    matched = true;
                }
            }
            wire::Found::Address { address, .. } => {
                addresses.push(IpAddr::V4(address));
            }
            wire::Found::Service { .. } | wire::Found::Target { .. } => {}
        }
    }
    if !matched {
        return Vec::new();
    }
    if !addresses.contains(&from) {
        addresses.push(from);
    }
    addresses
}

fn is_lyra_browse(message: &Message) -> bool {
    message.metadata.id == 0
        && message.queries.len() == 1
        && message.queries[0].mdns_unicast_response()
        && message.queries[0].query_type() == RecordType::PTR
        && wire::normalise(message.queries[0].name()) == SERVICE_TYPE
}

fn route_addresses(peer: SocketAddr) -> io::Result<Option<(String, Vec<IpAddr>)>> {
    let route = UdpSocket::bind("0.0.0.0:0")?;
    route.connect(peer)?;
    let source = route.local_addr()?.ip();
    let adapters = if_addrs::get_if_addrs()?;
    let Some(adapter) = adapters.iter().find(|adapter| adapter.ip() == source) else {
        return Ok(None);
    };
    let mut addresses = vec![source];
    if let Some(v6) = adapters
        .iter()
        .find(|other| other.name == adapter.name && other.ip().is_ipv6())
    {
        addresses.push(v6.ip());
    }
    Ok(Some((adapter.name.clone(), addresses)))
}

/// Formats a unicast reply to an ephemeral-port DNS client (RFC 6762 § 6.7).
fn format_legacy_reply(query: &Message, reply: &mut Message) {
    reply.queries.clone_from(&query.queries);
    for record in &mut reply.answers {
        record.ttl = record.ttl.min(10);
        record.mdns_cache_flush = false;
    }
}

fn to_io(error: hickory_proto::ProtoError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, error)
}

fn encode(message: &Message) -> io::Result<Vec<u8>> {
    message.to_vec().map_err(to_io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_proto::discovery::SERVICE_TYPE;

    fn sample_txt() -> TxtRecord {
        let mut record = TxtRecord::default();
        record.insert(
            mc_proto::discovery::TXT_KEY_APP_DATA,
            "AkEBGis8TaGyAAjZP7dsAwEDGgoDAYwXAQEgIwAjApS4AglYaWFvbWkgOTk=",
        );
        record.insert(mc_proto::discovery::TXT_KEY_MEDIUM_TYPE, "256");
        record
    }

    fn responder() -> Option<Responder> {
        let socket = MdnsSocket::bind_with_timeout(Duration::from_millis(50)).ok()?;
        let did = DidShort::parse("0F1E2D3C").unwrap();
        Responder::with_socket(
            socket,
            did,
            sample_txt(),
            vec![std::net::Ipv4Addr::new(192, 168, 1, 4)],
        )
        .ok()
    }

    #[test]
    fn publishes_the_expected_record_set() {
        let Some(responder) = responder() else { return };
        let records = responder.records();
        let types: Vec<RecordType> = records
            .iter()
            .map(hickory_proto::rr::Record::record_type)
            .collect();
        assert!(types.contains(&RecordType::PTR));
        assert!(types.contains(&RecordType::SRV));
        assert!(types.contains(&RecordType::TXT));
        assert!(types.contains(&RecordType::A));

        let names: Vec<String> = records.iter().map(|r| wire::normalise(&r.name)).collect();
        assert!(names.contains(&SERVICE_TYPE.to_owned()));
        assert!(names.contains(&"0f1e2d3c._lyra-mdns._udp.local".to_owned()));
        assert!(names.contains(&"0f1e2d3c.local".to_owned()));
    }

    #[test]
    fn answering_a_ptr_question_returns_the_whole_set() {
        let Some(responder) = responder() else { return };
        let query = wire::query(&wire::service_name(), RecordType::PTR);
        let reply = responder.reply_for(&query);
        assert_ne!(reply.answers.len(), 0);
        assert!(
            reply
                .answers
                .iter()
                .any(|r| r.record_type() == RecordType::PTR)
        );
    }

    #[test]
    fn a_legacy_reply_echoes_the_question_with_a_short_ttl() {
        let Some(responder) = responder() else { return };
        let mut instance = responder.instance.clone();
        instance.set_fqdn(true);
        let mut question = wire::query(&instance, RecordType::TXT);
        question.metadata.id = 1729;
        let mut reply = responder.reply_for(&question);
        format_legacy_reply(&question, &mut reply);

        let response = Message::from_vec(&encode(&reply).unwrap()).unwrap();
        assert_eq!(response.metadata.id, 1729);
        assert_eq!(response.queries, question.queries);
        assert_eq!(response.answers.len(), 1);
        assert_eq!(response.answers[0].ttl, 10);
        assert!(!response.answers[0].mdns_cache_flush);
    }

    #[test]
    fn a_lyra_qu_browse_reply_has_target_records_in_the_additional_section() {
        let Some(responder) = responder() else { return };
        let mut query = wire::query(&wire::service_name(), RecordType::PTR);
        query.metadata.id = 0;
        query.queries[0].set_mdns_unicast_response(true);
        let query = Message::from_vec(&encode(&query).unwrap()).unwrap();
        assert!(is_lyra_browse(&query));
        let reply = responder
            .lyra_browse_reply("127.0.0.1:35500".parse().unwrap())
            .unwrap();
        let reply = Message::from_vec(&encode(&reply).unwrap()).unwrap();
        assert_eq!(reply.metadata.id, 0);
        assert_eq!(reply.queries.len(), 0);
        assert_eq!(reply.answers.len(), 1);
        assert_eq!(reply.answers[0].record_type(), RecordType::PTR);
        assert_eq!(reply.answers[0].ttl, 120);
        assert!(!reply.answers[0].mdns_cache_flush);
        assert_eq!(reply.additionals[0].record_type(), RecordType::SRV);
        assert_eq!(reply.additionals[1].record_type(), RecordType::TXT);
        assert_eq!(reply.additionals[2].record_type(), RecordType::A);
        assert!(
            reply
                .additionals
                .iter()
                .all(|record| record.mdns_cache_flush && record.ttl == 120)
        );
    }

    #[test]
    fn unrelated_questions_get_no_answer() {
        let Some(responder) = responder() else { return };
        let name = Name::from_str("printer._ipp._tcp.local.").unwrap();
        let query = wire::query(&name, RecordType::PTR);
        let reply = responder.reply_for(&query);
        assert_eq!(reply.answers.len(), 0);
    }

    #[test]
    fn a_question_for_our_host_returns_only_addresses() {
        let Some(responder) = responder() else { return };
        let name = responder.host.clone();
        let query = wire::query(&name, RecordType::A);
        let reply = responder.reply_for(&query);
        assert_ne!(reply.answers.len(), 0);
        assert!(
            reply
                .answers
                .iter()
                .all(|r| r.record_type() == RecordType::A)
        );
    }

    #[test]
    fn same_account_only_learns_matching_phone_and_blocks_strangers() {
        let Some(mut responder) = responder() else {
            return;
        };
        let own_ip = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 50));
        let stranger_ip = IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 99));

        // Sample phone advert in `sample_txt()` has account hash `b1 a2`? Decode it directly.
        let sample_advert =
            Advert::from_base64("AkEBGis8TaGyAAjZP7dsAwEDGgoDAYwXAQEgIwAjApS4AglYaWFvbWkgOTk=")
                .unwrap();
        let expected_hash = sample_advert.account_hash();
        let wrong_hash = [expected_hash[0] ^ 0xFF, expected_hash[1]];

        responder.set_visibility(Visibility::SameAccountOnly {
            account_hash: Some(expected_hash),
        });
        assert!(!responder.allows_query_from(own_ip));
        assert!(!responder.allows_query_from(stranger_ip));

        // Build a synthetic mDNS Response carrying `sample_txt()` + A record.
        let mut response = Message::response(0, hickory_proto::op::OpCode::Query);
        let inst = Name::from_str("1A2B3C4D._lyra-mdns._udp.local.").unwrap();
        let host = Name::from_str("1A2B3C4D.local.").unwrap();
        response.add_answer(wire::txt_record(inst, &sample_txt(), wire::RECORD_TTL));
        response.add_additional(wire::a_record(
            host,
            std::net::Ipv4Addr::new(192, 168, 1, 50),
            wire::RECORD_TTL,
        ));

        // Stranger account hash does not match.
        assert_eq!(
            matching_same_account_ips(&response, stranger_ip, responder.did, wrong_hash),
            Vec::<IpAddr>::new()
        );

        // Matching account hash extracts the phone IP and allows unicast queries.
        let learned = matching_same_account_ips(&response, own_ip, responder.did, expected_hash);
        assert_eq!(learned, vec![own_ip]);
        for ip in learned {
            responder.allowed_ips.insert(ip);
        }
        assert!(responder.allows_query_from(own_ip));
        assert!(!responder.allows_query_from(stranger_ip));
    }
}
