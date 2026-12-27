//! The peer table the browser fills in as records arrive.
//!
//! mDNS answers for one device arrive across several messages (a `PTR` from the
//! service type, then `SRV`/`TXT`/`A` for the instance), in any order, and a
//! responder may repeat any of them. The store therefore accumulates rather than
//! overwrites, and only reports a peer as usable once the parts needed to reach
//! it are all present.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use mc_proto::did::DidShort;
use mc_proto::discovery::TxtRecord;

use crate::wire::Found;

/// Everything learned about one lyra peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRecord {
    /// Short device id, decoded from the mDNS instance name.
    pub did: DidShort,
    /// Instance name as published, e.g. `1A2B3C4D._lyra-mdns._udp.local`.
    pub instance: String,
    /// Host name the instance points at, from the `SRV` record.
    pub host: Option<String>,
    /// Port from the `SRV` record. This is the mDNS port, not the TCP port.
    pub port: Option<u16>,
    /// The decoded TXT metadata, including the base64 `AppData` advert.
    pub txt: Option<TxtRecord>,
    /// Addresses resolved for the host.
    pub addresses: Vec<Ipv4Addr>,
}

impl PeerRecord {
    fn new(did: DidShort, instance: String) -> Self {
        Self {
            did,
            instance,
            host: None,
            port: None,
            txt: None,
            addresses: Vec::new(),
        }
    }

    /// Whether the peer has advertised enough to be contacted.
    #[must_use]
    pub fn is_reachable(&self) -> bool {
        self.host.is_some()
            && self.port.is_some()
            && self.advert().is_some()
            && !self.addresses.is_empty()
    }

    /// The advert the peer published, when it has been decoded.
    #[must_use]
    pub fn advert(&self) -> Option<&mc_proto::discovery::Advert> {
        self.txt.as_ref().and_then(|txt| txt.advert.as_ref())
    }

    /// Why the peer's `AppData` could not be decoded, if it was malformed.
    #[must_use]
    pub fn advert_error(&self) -> Option<mc_proto::discovery::AdvertError> {
        self.txt.as_ref().and_then(|txt| txt.advert_error)
    }

    /// The port the peer's lyra link listens on.
    ///
    /// Taken from the advert rather than the `SRV` record: the `SRV` port is the
    /// mDNS port (5353 on every capture), while the advert carries the port the
    /// link actually runs on.
    #[must_use]
    pub fn link_port(&self) -> Option<u16> {
        self.advert()
            .and_then(mc_proto::discovery::Advert::link_port)
    }

    /// The peer's model name, as the advert spells it.
    #[must_use]
    pub fn model_name(&self) -> Option<&str> {
        self.advert()
            .and_then(mc_proto::discovery::Advert::model_name)
    }

    /// The address a connexion to this peer should go to, when known.
    #[must_use]
    pub fn address(&self) -> Option<Ipv4Addr> {
        self.addresses.first().copied()
    }
}

/// A collection of peers keyed by short device id.
#[derive(Debug, Default)]
pub struct PeerStore {
    peers: BTreeMap<DidShort, PeerRecord>,
}

/// What changed in the store as the result of applying one record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Nothing new was learned.
    None,
    /// An existing peer gained information.
    Updated(DidShort),
    /// A peer was seen for the first time.
    Added(DidShort),
}

impl PeerStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Every peer seen so far.
    pub fn iter(&self) -> impl Iterator<Item = &PeerRecord> {
        self.peers.values()
    }

    /// Number of peers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.peers.len()
    }

    /// Whether no peers have been seen.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }

    /// Looks a peer up by device id.
    #[must_use]
    pub fn get(&self, did: &DidShort) -> Option<&PeerRecord> {
        self.peers.get(did)
    }

    /// Forgets a peer, for example when it goes away.
    pub fn remove(&mut self, did: &DidShort) -> Option<PeerRecord> {
        self.peers.remove(did)
    }

    /// Applies one decoded record.
    ///
    /// Records that do not carry a device id (an `A` record for an unrelated
    /// host, for instance) are ignored.
    pub fn apply(&mut self, found: &Found) -> Change {
        match found {
            Found::Service { instance } => {
                let Some(did) = crate::wire::did_from_instance(instance) else {
                    return Change::None;
                };
                if self.peers.contains_key(&did) {
                    return Change::None;
                }
                self.entry(did, instance.clone());
                Change::Added(did)
            }
            Found::Target {
                instance,
                host,
                port,
            } => {
                let Some(did) = crate::wire::did_from_instance(instance) else {
                    return Change::None;
                };
                let existed = self.peers.contains_key(&did);
                let peer = self.entry(did, instance.clone());
                let changed = peer.host.as_deref() != Some(host) || peer.port != Some(*port);
                peer.host = Some(host.clone());
                peer.port = Some(*port);
                if changed {
                    if existed {
                        Change::Updated(did)
                    } else {
                        Change::Added(did)
                    }
                } else {
                    Change::None
                }
            }
            Found::Txt {
                instance,
                txt: parsed,
            } => {
                let Some(did) = crate::wire::did_from_instance(instance) else {
                    return Change::None;
                };
                let existed = self.peers.contains_key(&did);
                let peer = self.entry(did, instance.clone());
                let changed = peer.txt.as_ref() != Some(parsed);
                peer.txt = Some(parsed.clone());
                if changed {
                    if existed {
                        Change::Updated(did)
                    } else {
                        Change::Added(did)
                    }
                } else {
                    Change::None
                }
            }
            Found::Address { host, address } => {
                // Addresses belong to host names, so attach them to every peer
                // whose SRV target resolves to this host.
                let mut change = Change::None;
                for peer in self.peers.values_mut() {
                    if peer.host.as_deref() != Some(host.as_str()) {
                        continue;
                    }
                    if peer.addresses.contains(address) {
                        continue;
                    }
                    peer.addresses.push(*address);
                    peer.addresses.sort();
                    change = Change::Updated(peer.did);
                }
                change
            }
        }
    }

    fn entry(&mut self, did: DidShort, instance: String) -> &mut PeerRecord {
        self.peers
            .entry(did)
            .or_insert_with(|| PeerRecord::new(did, instance))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTANCE: &str = "1A2B3C4D._lyra-mdns._udp.local.";
    const HOST: &str = "1a2b3c4d.local";

    fn sample_txt() -> TxtRecord {
        let mut record = TxtRecord::default();
        record.insert(
            mc_proto::discovery::TXT_KEY_APP_DATA,
            "AkEBGis8TaGyAAjZP7dsAwEDGgoDAYwXAQEgIwAjApS4AglYaWFvbWkgOTk=",
        );
        record.insert(mc_proto::discovery::TXT_KEY_MEDIUM_TYPE, "256");
        record
    }

    fn service() -> Found {
        Found::Service {
            instance: INSTANCE.to_owned(),
        }
    }

    fn target() -> Found {
        Found::Target {
            instance: INSTANCE.to_owned(),
            host: HOST.to_owned(),
            port: 5353,
        }
    }

    fn txt() -> Found {
        Found::Txt {
            instance: INSTANCE.to_owned(),
            txt: sample_txt(),
        }
    }

    fn address() -> Found {
        Found::Address {
            host: HOST.to_owned(),
            address: Ipv4Addr::new(192, 168, 1, 6),
        }
    }

    #[test]
    fn assembling_all_parts_makes_a_peer_reachable() {
        let mut store = PeerStore::new();
        store.apply(&service());
        assert_eq!(store.len(), 1);
        assert!(
            !store
                .get(&DidShort::parse("1A2B3C4D").unwrap())
                .unwrap()
                .is_reachable()
        );

        store.apply(&target());
        store.apply(&txt());
        // The A record arrives after the SRV, so it must attach retroactively.
        store.apply(&address());

        let peer = store.get(&DidShort::parse("1A2B3C4D").unwrap()).unwrap();
        assert!(peer.is_reachable());
        assert_eq!(peer.address(), Some(Ipv4Addr::new(192, 168, 1, 6)));
        assert_eq!(peer.port, Some(5353));
        assert_eq!(peer.txt.as_ref(), Some(&sample_txt()));
    }

    #[test]
    fn records_after_the_first_are_updates_then_nothing() {
        let mut store = PeerStore::new();
        let did = DidShort::parse("1A2B3C4D").unwrap();

        // The PTR creates the peer.
        assert_eq!(store.apply(&service()), Change::Added(did));
        // Each later part enriches it.
        assert_eq!(store.apply(&target()), Change::Updated(did));
        assert_eq!(store.apply(&txt()), Change::Updated(did));
        assert_eq!(store.apply(&address()), Change::Updated(did));
        // Repeats of anything already known change nothing.
        assert_eq!(store.apply(&service()), Change::None);
        assert_eq!(store.apply(&target()), Change::None);
        assert_eq!(store.apply(&txt()), Change::None);
        assert_eq!(store.apply(&address()), Change::None);
    }

    #[test]
    fn a_record_seen_before_the_ptr_creates_the_peer() {
        let mut store = PeerStore::new();
        let did = DidShort::parse("1A2B3C4D").unwrap();
        assert_eq!(store.apply(&target()), Change::Added(did));
        assert_eq!(store.apply(&service()), Change::None);
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn records_without_a_device_id_are_ignored() {
        let mut store = PeerStore::new();
        let other = Found::Service {
            instance: "printer._ipp._tcp.local.".to_owned(),
        };
        assert_eq!(store.apply(&other), Change::None);
        assert!(store.is_empty());
    }

    #[test]
    fn address_for_an_unknown_host_changes_nothing() {
        let mut store = PeerStore::new();
        store.apply(&service());
        store.apply(&target());
        let unrelated = Found::Address {
            host: "somebody-else.local".to_owned(),
            address: Ipv4Addr::new(10, 0, 0, 1),
        };
        assert_eq!(store.apply(&unrelated), Change::None);
        let peer = store.get(&DidShort::parse("1A2B3C4D").unwrap()).unwrap();
        assert_eq!(peer.addresses.len(), 0);
    }

    #[test]
    fn peers_can_be_forgotten() {
        let mut store = PeerStore::new();
        store.apply(&service());
        let did = DidShort::parse("1A2B3C4D").unwrap();
        assert!(store.remove(&did).is_some());
        assert!(store.is_empty());
    }
}
