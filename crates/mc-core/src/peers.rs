//! Discovery and cache policy. Hosts provide scan results and a clock.

use std::collections::{HashMap, HashSet};

use mc_ble::BleHint;
use serde::{Deserialize, Serialize};

/// Maximum number of remembered endpoints when no limit is specified.
pub const CACHE_LIMIT: usize = 8;
/// Retain a peer across missed scans for 30 minutes.
pub const LIVE_TTL_SECS: f64 = 1800.0;

/// A nearby Lyra device discovered via `_lyra-mdns._udp`, BLE `FC66`, or direct probe.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiscoveredPeer {
    /// Peer short device ID.
    pub did: String,
    /// Human-readable device model or advertised name.
    pub name: String,
    /// Peer IPv4 address.
    pub ip: String,
    /// Peer UDP/KCP link port from the mDNS `AppData` advert.
    pub port: u16,
    /// Four-hex-character account hash advertised by the peer.
    pub uid_hash_hex: String,
    /// Whether `uid_hash_hex` matches the local Xiaomi account hash.
    pub same_account: bool,
}

impl DiscoveredPeer {
    fn key(&self) -> String {
        self.did.to_ascii_uppercase()
    }

    fn address(&self) -> String {
        format!("{}:{}", self.ip, self.port)
    }
}

/// Extract a marketed model from an owner-prefixed device name.
#[must_use]
pub fn xiaomi_model(value: &str) -> Option<&str> {
    let text = value.trim();
    let model = text.rsplit_once('的').map_or(text, |(_, tail)| tail.trim());
    let lower = model.to_ascii_lowercase();
    ["xiaomi ", "redmi ", "poco ", "mi ", "小米", "红米"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        .then_some(model)
}

/// Retain only a name, never an old endpoint or account state.
pub fn resolve_names(fresh: &mut [DiscoveredPeer], cached: &[DiscoveredPeer]) {
    for peer in fresh {
        let prior = cached
            .iter()
            .find(|old| {
                old.did.eq_ignore_ascii_case(&peer.did)
                    && old.uid_hash_hex.eq_ignore_ascii_case(&peer.uid_hash_hex)
            })
            .map(|p| p.name.trim())
            .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(&peer.did));
        let name = peer.name.trim();
        let resolved = xiaomi_model(name)
            .or_else(|| prior.and_then(xiaomi_model))
            .or_else(|| (!name.is_empty() && !name.eq_ignore_ascii_case(&peer.did)).then_some(name))
            .or(prior)
            .unwrap_or(&peer.did);
        peer.name = resolved.to_owned();
    }
}

/// Prefer fresh observations, keeping the first usable entry per DID.
#[must_use]
pub fn remembered(
    existing: Vec<DiscoveredPeer>,
    fresh: Vec<DiscoveredPeer>,
    limit: Option<usize>,
) -> Vec<DiscoveredPeer> {
    let mut seen = HashSet::new();
    fresh
        .into_iter()
        .chain(existing)
        .filter(|peer| {
            !peer.did.trim().is_empty()
                && !peer.ip.trim().is_empty()
                && peer.port != 0
                && seen.insert(peer.key())
        })
        .take(limit.unwrap_or(CACHE_LIMIT))
        .collect()
}

/// Put same-account peers first and break ties deterministically.
pub fn sort_peers(peers: &mut [DiscoveredPeer]) {
    peers.sort_by(|left, right| {
        right
            .same_account
            .cmp(&left.same_account)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.did.cmp(&right.did))
    });
}

/// Current peers and observation times in seconds, using the caller's clock.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerSnapshot {
    /// Visible peers, with one address per device.
    pub peers: Vec<DiscoveredPeer>,
    /// Last observation for each visible DID.
    pub last_seen: HashMap<String, f64>,
}

impl PeerSnapshot {
    /// Keep recent observations, then let new observations replace previous addresses.
    pub fn refresh(&mut self, discovered: Vec<DiscoveredPeer>, now: f64, ttl: Option<f64>) {
        let ttl = ttl.unwrap_or(LIVE_TTL_SECS);
        let mut active = HashMap::new();
        for peer in self.peers.drain(..) {
            if let Some(&seen) = self
                .last_seen
                .get(&peer.did)
                .filter(|&&time| now - time <= ttl)
            {
                active.insert(peer.key(), (peer, seen));
            }
        }
        self.last_seen.clear();
        for peer in discovered {
            active.insert(peer.key(), (peer, now));
        }
        for (peer, seen) in active.into_values() {
            self.last_seen.insert(peer.did.clone(), seen);
            self.peers.push(peer);
        }
        sort_peers(&mut self.peers);
    }
}

/// Direct probes to run in addition to mDNS discovery.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbePlan {
    /// Unique socket addresses in priority order.
    pub targets: Vec<String>,
    /// A usable alternative discovery source exists even if mDNS failed.
    pub has_fallback: bool,
}

/// Use BLE hints first, followed by cached addresses for devices absent from mDNS.
/// Hints influence ordering only. Same-account authentication remains mandatory.
#[must_use]
pub fn plan_probes(
    mdns: &[DiscoveredPeer],
    mut hints: Vec<BleHint>,
    cached: &[DiscoveredPeer],
    local_did: Option<&str>,
    local_hash: Option<&str>,
) -> ProbePlan {
    let is_local = |did: &str| local_did.is_some_and(|id| id.eq_ignore_ascii_case(did));
    hints.retain(|hint| !is_local(&hint.did));
    hints.sort_by_cached_key(|hint| {
        (
            !local_hash.is_some_and(|hash| hash.eq_ignore_ascii_case(&hint.uid_hash_hex)),
            hint.did.clone(),
        )
    });
    let mut seen: HashSet<_> = mdns.iter().map(DiscoveredPeer::address).collect();
    let known: HashSet<_> = mdns.iter().map(DiscoveredPeer::key).collect();
    let targets = hints
        .iter()
        .map(|h| format!("{}:{}", h.ip, h.port))
        .chain(
            cached
                .iter()
                .filter(|p| !is_local(&p.did) && !known.contains(&p.key()))
                .map(DiscoveredPeer::address),
        )
        .filter(|addr| seen.insert(addr.clone()))
        .collect();
    ProbePlan {
        targets,
        has_fallback: !hints.is_empty() || cached.iter().any(|p| !is_local(&p.did)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(did: &str, port: u16) -> DiscoveredPeer {
        DiscoveredPeer {
            did: did.into(),
            name: did.into(),
            ip: "192.0.2.1".into(),
            port,
            uid_hash_hex: "0000".into(),
            same_account: false,
        }
    }

    #[test]
    fn model_outlives_incomplete_advert_but_not_account_change() {
        let mut old = peer("ABC", 1);
        old.name = "小明的Xiaomi Pad 6 Pro".into();
        let mut fresh = [peer("abc", 2)];
        resolve_names(&mut fresh, std::slice::from_ref(&old));
        assert_eq!(fresh[0].name, "Xiaomi Pad 6 Pro");
        assert_eq!(fresh[0].port, 2);
        fresh[0].uid_hash_hex = "1234".into();
        fresh[0].name = "我的手机".into();
        resolve_names(&mut fresh, &[old]);
        assert_eq!(fresh[0].name, "我的手机");
    }

    #[test]
    fn cache_uses_first_valid_did_case_insensitively() {
        let peers = vec![
            peer(" ", 4),
            peer("a", 0),
            peer("A", 42),
            peer("a", 1),
            peer("B", 9),
        ];
        assert_eq!(remembered(peers.clone(), vec![], Some(0)), Vec::new());
        assert_eq!(
            remembered(vec![peer("a", 1)], vec![peer("A", 2)], None),
            [peer("A", 2)]
        );
        assert_eq!(remembered(peers, vec![], Some(1)), [peer("A", 42)]);
    }

    #[test]
    fn keeps_ttl_boundary_and_replaces_changed_addresses() {
        let mut snapshot = PeerSnapshot::default();
        snapshot.refresh(vec![peer("abc", 1), peer("B", 2)], 0.0, None);
        let mut updated = peer("ABC", 3);
        updated.same_account = true;
        snapshot.refresh(vec![updated.clone()], LIVE_TTL_SECS, None);
        assert_eq!(snapshot.peers, [updated.clone(), peer("B", 2)]);
        snapshot.refresh(vec![], LIVE_TTL_SECS + 1.0, None);
        assert_eq!(snapshot.peers, [updated]);
        assert_eq!(
            snapshot.last_seen,
            HashMap::from([("ABC".into(), LIVE_TTL_SECS)])
        );
    }

    #[test]
    fn probes_prioritize_account_and_skip_self_duplicates_and_known_devices() {
        let hint = |did: &str, port, hash: &str| BleHint {
            did: did.into(),
            uid_hash_hex: hash.into(),
            ip: "192.0.2.1".parse().unwrap(),
            port,
            device_type: 1,
        };
        let plan = plan_probes(
            &[peer("D", 4)],
            vec![
                hint("a", 1, "0000"),
                hint("b", 2, "AF00"),
                hint("c", 3, "0000"),
                hint("d", 4, "0000"),
            ],
            &[peer("d", 5), peer("B", 2), peer("E", 6)],
            Some("C"),
            Some("af00"),
        );
        assert_eq!(plan.targets, ["192.0.2.1:2", "192.0.2.1:1", "192.0.2.1:6"]);
        assert!(plan.has_fallback);
    }
}
