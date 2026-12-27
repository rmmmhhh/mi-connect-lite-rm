//! Browsing for lyra peers over multicast DNS.
//!
//! The loop is deliberately simple and synchronous: send a `PTR` question for the
//! service type, then read whatever arrives and fold it into a [`PeerStore`].
//! When a `PTR` names an instance the browser has not resolved yet, it asks for
//! that instance's records straight away, which shortens discovery from "wait for
//! the next announcement" to one round trip.
//!
//! Queries go out **without** the unicast-response bit so that answers are
//! multicast. That matters on this host: several processes bind `:5353`, and
//! while multicast fans out to all of them, a unicast answer would be delivered
//! to only one arbitrary socket.

use std::io;
use std::str::FromStr;
use std::time::{Duration, Instant};

use hickory_proto::op::Message;
use hickory_proto::rr::{Name, RecordType};
use mc_proto::did::DidShort;
use mc_proto::discovery::DEFAULT_DISCOVERY_FREQUENCY_MS;

use crate::peer::{Change, PeerStore};
use crate::socket::MdnsSocket;
use crate::wire;

/// Largest mDNS datagram this browser will read.
const READ_BUFFER: usize = 9000;

/// How many unresolved instances to keep asking about per poll.
const MAX_PENDING_RESOLVES: usize = 32;

/// Maximum unicast-port datagrams drained per `poll()` call.
const MAX_UNICAST_DRAIN: usize = 16;

/// Short read timeout on the shared `:5353` socket so unicast `QU=1` replies
/// and pending `ANY` resolves are never stalled behind a 500 ms wait.
const POLL_READ_TIMEOUT: Duration = Duration::from_millis(50);

/// A running lyra discovery browser.
#[derive(Debug)]
pub struct Browser {
    socket: MdnsSocket,
    unicast_socket: Option<MdnsSocket>,
    store: PeerStore,
    service: Name,
    interval: Duration,
    last_query: Option<Instant>,
    pending: Vec<Name>,
    buffer: Vec<u8>,
}

impl Browser {
    /// Creates a browser, binding the mDNS port and joining the group.
    pub fn new() -> io::Result<Self> {
        let socket = MdnsSocket::bind_with_timeout(POLL_READ_TIMEOUT)?;
        let unicast_socket = MdnsSocket::bind_ephemeral(Duration::ZERO).ok();
        Ok(Self {
            socket,
            unicast_socket,
            store: PeerStore::new(),
            service: wire::service_name(),
            interval: Duration::from_millis(u64::from(DEFAULT_DISCOVERY_FREQUENCY_MS)),
            last_query: None,
            pending: Vec::new(),
            buffer: vec![0; READ_BUFFER],
        })
    }

    /// Uses a specific poll interval instead of lyra's default 2000 ms.
    #[must_use]
    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// The peers discovered so far.
    #[must_use]
    pub fn peers(&self) -> &PeerStore {
        &self.store
    }

    /// The local interfaces the group was joined on.
    #[must_use]
    pub fn interfaces(&self) -> &[std::net::Ipv4Addr] {
        self.socket.interfaces()
    }

    /// Sends the service-type question if the interval has elapsed.
    pub fn query_if_due(&mut self) -> io::Result<bool> {
        let due = self
            .last_query
            .is_none_or(|sent| sent.elapsed() >= self.interval);
        if !due {
            return Ok(false);
        }
        self.last_query = Some(Instant::now());
        let message = wire::query(&self.service, RecordType::PTR);
        self.socket.send_multicast(&encode(&message)?)?;
        if let Some(unicast) = &self.unicast_socket {
            let qu_message = wire::unicast_query(&self.service, RecordType::PTR);
            if let Ok(encoded) = encode(&qu_message) {
                let _ = unicast.send_multicast(&encoded);
            }
        }
        Ok(true)
    }

    /// Reads and processes available datagrams.
    ///
    /// Returns the changes received datagrams caused. A read timeout yields an empty
    /// vector, which makes this safe to call in a tight loop.
    pub fn poll(&mut self) -> io::Result<Vec<Change>> {
        let mut changes = Vec::new();

        // Drain pending resolves first: they are one-shot questions.
        self.flush_pending_resolves()?;
        self.drain_unicast(&mut changes);
        self.flush_pending_resolves()?;

        if let Some((length, _from)) = self.socket.recv(&mut self.buffer)? {
            let packet = self.buffer[..length].to_vec();
            changes.extend(self.process_datagram(&packet));
        }

        // Drain any unicast replies that arrived while waiting on `:5353`,
        // then immediately send resolves for newly discovered instances.
        self.drain_unicast(&mut changes);
        self.flush_pending_resolves()?;
        Ok(changes)
    }

    fn flush_pending_resolves(&mut self) -> io::Result<()> {
        let pending: Vec<Name> = self.pending.drain(..).take(MAX_PENDING_RESOLVES).collect();
        for instance in pending {
            let message = wire::any_query(&instance);
            self.socket.send_multicast(&encode(&message)?)?;
            if let Some(unicast) = &self.unicast_socket {
                let qu_message = wire::unicast_query(&instance, RecordType::ANY);
                if let Ok(encoded) = encode(&qu_message) {
                    let _ = unicast.send_multicast(&encoded);
                }
            }
        }
        Ok(())
    }

    fn drain_unicast(&mut self, changes: &mut Vec<Change>) {
        let Some(unicast) = &self.unicast_socket else {
            return;
        };
        let mut drained = Vec::new();
        for _ in 0..MAX_UNICAST_DRAIN {
            match unicast.recv(&mut self.buffer) {
                Ok(Some((length, _from))) => drained.push(self.buffer[..length].to_vec()),
                Ok(None) | Err(_) => break,
            }
        }
        for packet in drained {
            changes.extend(self.process_datagram(&packet));
        }
    }

    fn process_datagram(&mut self, packet: &[u8]) -> Vec<Change> {
        let mut changes = Vec::new();
        let Ok(message) = Message::from_vec(packet) else {
            // Malformed or non-DNS traffic on the group is not our problem.
            return changes;
        };

        let mut seen_services = Vec::new();
        for found in wire::read(&message) {
            if let wire::Found::Service { instance } = &found {
                seen_services.push(instance.clone());
            }
            let change = self.store.apply(&found);
            if change != Change::None {
                changes.push(change);
            }
        }

        for instance in seen_services {
            let already_resolved = crate::wire::did_from_instance(&instance)
                .and_then(|did| self.store.get(&did))
                .is_some_and(crate::peer::PeerRecord::is_reachable);
            if !already_resolved
                && let Ok(name) = Name::from_str(&instance)
                && !self.pending.contains(&name)
            {
                self.pending.push(name);
            }
        }
        changes
    }

    /// Runs the browser for a fixed amount of time, returning the peers found.
    pub fn run_for(&mut self, duration: Duration) -> io::Result<Vec<DidShort>> {
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            self.query_if_due()?;
            self.poll()?;
        }
        Ok(self.store.iter().map(|peer| peer.did).collect())
    }
}

fn encode(message: &Message) -> io::Result<Vec<u8>> {
    message
        .to_vec()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_binds_and_reports_a_service_name() {
        let Ok(mut browser) = Browser::new().map(|b| b.with_interval(Duration::from_millis(10)))
        else {
            // Binding :5353 can legitimately fail on a locked-down host.
            return;
        };
        assert_eq!(browser.peers().len(), 0);
        // The first query is always due; skip if the host denies multicast sends
        // (e.g. macOS Local Network privacy returning EHOSTUNREACH).
        match browser.query_if_due() {
            Ok(sent) => assert!(sent),
            Err(_) => return,
        }
        // And the second one is not, because the interval has not elapsed.
        assert!(!browser.query_if_due().unwrap_or(true));
    }

    #[test]
    fn process_datagram_queues_pending_only_for_unresolved_peers() {
        let Ok(mut browser) = Browser::new() else {
            return;
        };
        let did = DidShort::parse("1A2B3C4D").expect("valid did");
        let instance = Name::from_str("1a2b3c4d._lyra-mdns._udp.local.").expect("valid instance");
        let host = Name::from_str("1a2b3c4d.local.").expect("valid host");

        // Bare PTR leaves the peer unresolved, so an ANY resolve must be queued.
        let mut ptr_only = Message::response(0, hickory_proto::op::OpCode::Query);
        ptr_only.add_answer(wire::ptr_record(instance.clone(), wire::RECORD_TTL));
        browser.process_datagram(&encode(&ptr_only).expect("encode ptr"));
        assert_eq!(browser.pending.len(), 1);
        browser.pending.clear();

        // Full PTR + SRV + TXT + A resolves the peer immediately, so no extra
        // ANY resolve needs to be queued.
        let advert = mc_proto::discovery::Advert::synthetic(did, [0x12, 0x34], "Xiaomi 16", 47759);
        let txt = mc_proto::discovery::TxtRecord {
            advert: Some(advert),
            ..Default::default()
        };
        let mut full = Message::response(0, hickory_proto::op::OpCode::Query);
        full.add_answer(wire::ptr_record(instance.clone(), wire::RECORD_TTL));
        full.add_additional(wire::srv_record(
            instance.clone(),
            host.clone(),
            5353,
            wire::RECORD_TTL,
        ));
        full.add_additional(wire::txt_record(instance, &txt, wire::RECORD_TTL));
        full.add_additional(wire::a_record(
            host,
            std::net::Ipv4Addr::new(192, 168, 1, 3),
            wire::RECORD_TTL,
        ));
        browser.process_datagram(&encode(&full).expect("encode full"));
        assert_eq!(browser.pending, Vec::<Name>::new());
        let peer = browser.peers().get(&did).expect("peer stored");
        assert!(peer.is_reachable());
        assert_eq!(peer.link_port(), Some(47759));
    }

    #[test]
    fn an_issue_shaped_appdata_never_yields_the_shifted_port() {
        // The Xiaomi 13 layout from issue #2: a 5-byte leading record, the live
        // port at 0x13 and a UTF-8 name followed by trailing records. Byte-for
        // -byte output from the browser must be 37977, not the old reader's 384.
        let Ok(mut browser) = Browser::new() else {
            return;
        };
        let did = DidShort::parse("11223344").expect("valid did");
        let instance = Name::from_str("11223344._lyra-mdns._udp.local.").expect("instance");
        let host = Name::from_str("11223344.local.").expect("host");
        let mut raw = vec![0x02, 0x41, 0x01, 0x11, 0x22, 0x33, 0x44, 0xa1, 0xb2];
        raw.extend_from_slice(&[0x00, 0x05, 0x19, 0x2f, 0x17, 0x0b, 0x03]);
        raw.extend_from_slice(&[0x0a, 0x03, 0x01, 0x94, 0x59]);
        raw.extend_from_slice(&[0x01, 0x01, 0x80]);
        raw.extend_from_slice(&[0x02, 0x12]);
        raw.extend_from_slice(b"Xiaomi 13 Test Box");
        raw.extend_from_slice(&[0x25, 0x01, 0x04, 0x25, 0x01, 0x01]);
        assert_eq!(raw.len(), 50);
        let advert = mc_proto::discovery::Advert::from_bytes(raw).expect("decodes");
        let txt = mc_proto::discovery::TxtRecord {
            advert: Some(advert),
            ..Default::default()
        };
        let mut full = Message::response(0, hickory_proto::op::OpCode::Query);
        full.add_answer(wire::ptr_record(instance.clone(), wire::RECORD_TTL));
        full.add_additional(wire::srv_record(
            instance.clone(),
            host.clone(),
            5353,
            wire::RECORD_TTL,
        ));
        full.add_additional(wire::txt_record(instance, &txt, wire::RECORD_TTL));
        full.add_additional(wire::a_record(
            host,
            std::net::Ipv4Addr::new(192, 168, 1, 13),
            wire::RECORD_TTL,
        ));
        browser.process_datagram(&encode(&full).expect("encode full"));
        let peer = browser.peers().get(&did).expect("peer stored");
        assert_eq!(peer.link_port(), Some(37_977));
        assert_eq!(peer.model_name(), Some("Xiaomi 13 Test Box"));
    }
}
