//! Discovery and cache policy. Hosts provide scan results and a clock.

use std::collections::{HashMap, HashSet};

use mc_ble::BleHint;
use serde::{Deserialize, Serialize};

/// Maximum number of remembered endpoints when no limit is specified.
pub const CACHE_LIMIT: usize = 8;
/// Retain a peer across missed scans for 30 minutes.
pub const LIVE_TTL_SECS: f64 = 1800.0;

/// How an endpoint was obtained, ordered by trust.
///
/// A manually entered address that answered a `Hello` probe, or a peer that
/// accepted a connection, has proved its address works. mDNS only advertises
/// where a device believes it listens, so a later mDNS refresh or a stale scan
/// must not silently replace a proven endpoint with an unverified one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerSource {
    /// Ordinary LAN discovery (mDNS, BLE hint or batch probe).
    #[default]
    Discovery,
    /// A manually entered `IP:port` confirmed by a `Hello` probe.
    Manual,
    /// The peer accepted a connection at this address.
    Connected,
}

impl PeerSource {
    /// Whether this is ordinary, unverified discovery.
    #[must_use]
    pub fn is_discovered(&self) -> bool {
        matches!(self, Self::Discovery)
    }

    /// Marks a peer as confirmed by a manual `Hello` probe.
    pub fn mark_manual(peer: &mut DiscoveredPeer) {
        peer.source = Self::Manual;
    }

    /// Marks a peer as the target of a successful connection; stronger than a
    /// manual probe, which only proves a `Hello` reply.
    pub fn mark_connected(peer: &mut DiscoveredPeer) {
        peer.source = Self::Connected;
    }
}

/// Lyra device type for a Xiaomi PC (`TYPE_PC` in `mc-proto`).
const DEVICE_TYPE_PC: u8 = 4;
/// Lyra device type for an `iMac` (`TYPE_IMAC` in `mc-proto`).
const DEVICE_TYPE_IMAC: u8 = 13;
/// Lyra device type for a `MacBook` (`TYPE_COMPUTER` in `mc-proto`).
const DEVICE_TYPE_COMPUTER: u8 = 14;
/// Lyra device type for a `Mac Studio` (`TYPE_MAC_STUDIO` in `mc-proto`).
const DEVICE_TYPE_MAC_STUDIO: u8 = 15;
/// Lyra device type for a `Mac Mini` (`TYPE_MAC_MINI` in `mc-proto`).
const DEVICE_TYPE_MAC_MINI: u8 = 16;
/// Maximum nearby device count that uses side-by-side direct-drop cards in
/// the quick-send shelf before switching to hover-switch pills + a shared dropzone.
pub const DROP_SHELF_DIRECT_CARD_MAX: usize = 3;

/// Lyra device type for a `Mac Pro` (`TYPE_MAC_PRO` in `mc-proto`).
const DEVICE_TYPE_MAC_PRO: u8 = 17;
/// Lyra device type for another PC (`TYPE_OTHER_PC` in `mc-proto`).
const DEVICE_TYPE_OTHER_PC: u8 = 21;

/// Returns whether a Lyra device type identifies a computer peer rather than a
/// phone or tablet.
#[must_use]
pub const fn is_computer_device_type(device_type: u8) -> bool {
    matches!(
        device_type,
        DEVICE_TYPE_PC
            | DEVICE_TYPE_IMAC
            | DEVICE_TYPE_COMPUTER
            | DEVICE_TYPE_MAC_STUDIO
            | DEVICE_TYPE_MAC_MINI
            | DEVICE_TYPE_MAC_PRO
            | DEVICE_TYPE_OTHER_PC
    )
}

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
    /// Optional Lyra device type (`14` / `21` for computers). Older caches
    /// omit this field and decode as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_type: Option<u8>,
    /// How this endpoint was obtained. Older caches omit the field and default
    /// to [`PeerSource::Discovery`]; discovery peers are serialized without it
    /// so old readers keep working.
    #[serde(default, skip_serializing_if = "PeerSource::is_discovered")]
    pub source: PeerSource,
}

impl DiscoveredPeer {
    /// Whether this peer advertises itself as a computer (`4`, `13..=17`, or `21`)
    /// rather than a phone or tablet.
    #[must_use]
    pub const fn is_computer(&self) -> bool {
        match self.device_type {
            Some(dt) => is_computer_device_type(dt),
            None => false,
        }
    }

    fn key(&self) -> String {
        self.did.to_ascii_uppercase()
    }

    fn address(&self) -> String {
        format!("{}:{}", self.ip, self.port)
    }

    fn is_usable(&self) -> bool {
        !self.did.trim().is_empty() && !self.ip.trim().is_empty() && self.port != 0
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

/// Returns `true` when `error` indicates the peer address is unreachable at
/// the OS/routing layer (e.g. `Host is down` / `No route to host`) rather
/// than a transient sleep timeout.
#[must_use]
pub fn is_hard_unreachable_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("host is down")
        || lower.contains("os error 64")
        || lower.contains("os error 10064")
        || lower.contains("no route to host")
        || lower.contains("os error 65")
        || lower.contains("os error 10065")
        || lower.contains("network is unreachable")
        || lower.contains("os error 51")
        || lower.contains("os error 10051")
        || lower.contains("connection refused")
}

/// Computes probed `ip:port` targets that should be evicted from both live
/// snapshots and persisted caches.
///
/// A failed probe target is evicted when:
/// * its failure is a hard OS unreachable error (`Host is down`, `No route to
///   host`, etc.), indicating the old DHCP address is gone; or
/// * the cached peer at that address was freshly observed during this round
///   (`fresh_discovered`, i.e. mDNS + responding probes) at a different
///   `ip:port`, proving the device moved to a new address or port.
///
/// Targets that answered the probe (`responded`) are never evicted, and a
/// plain timeout with no live replacement keeps the cached entry as a future
/// probe fallback when the phone wakes back up on the same IP.
#[must_use]
pub fn evictable_probe_targets(
    targets: &[String],
    responded: &[DiscoveredPeer],
    failures: &[String],
    fresh_discovered: &[DiscoveredPeer],
    cached: &[DiscoveredPeer],
) -> Vec<String> {
    let responded_addrs: HashSet<String> = responded.iter().map(DiscoveredPeer::address).collect();
    let mut out = Vec::new();
    for target in targets {
        let trimmed = target.trim();
        if trimmed.is_empty() || responded_addrs.contains(trimmed) {
            continue;
        }
        let hard_unreachable = failures
            .iter()
            .any(|msg| msg.contains(trimmed) && is_hard_unreachable_error(msg));
        let moved_elsewhere = cached
            .iter()
            .find(|peer| peer.address() == trimmed)
            .is_some_and(|old| {
                fresh_discovered.iter().any(|live| {
                    live.did.eq_ignore_ascii_case(&old.did) && live.address() != trimmed
                })
            });
        if (hard_unreachable || moved_elsewhere) && !out.iter().any(|existing| existing == trimmed)
        {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Removes every peer whose `ip:port` appears in `unreachable_addrs`.
/// Returns the number of removed entries.
pub fn prune_unreachable_endpoints(
    peers: &mut Vec<DiscoveredPeer>,
    unreachable_addrs: &[String],
) -> usize {
    if unreachable_addrs.is_empty() {
        return 0;
    }
    let drop_set: HashSet<&str> = unreachable_addrs
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|addr| !addr.is_empty())
        .collect();
    let before = peers.len();
    peers.retain(|peer| !drop_set.contains(peer.address().as_str()));
    before - peers.len()
}

/// Removes every peer for `did` whose IP differs from `observed_ip`.
/// Returns the number of removed entries.
pub fn prune_stale_did_ip(peers: &mut Vec<DiscoveredPeer>, did: &str, observed_ip: &str) -> usize {
    let did = did.trim();
    let observed_ip = observed_ip.trim();
    if did.is_empty() || observed_ip.is_empty() {
        return 0;
    }
    let before = peers.len();
    peers.retain(|peer| !peer.did.eq_ignore_ascii_case(did) || peer.ip == observed_ip);
    before - peers.len()
}

/// Merges observations, keeping one usable entry per DID.
///
/// A verified (manual or connected) endpoint outranks ordinary discovery and
/// is kept even when a fresher conflicting observation arrives. Two entries of
/// equal rank keep the earlier one, so `fresh` observations replace `existing`
/// while preserving each list's ordering.
#[must_use]
pub fn remembered(
    existing: Vec<DiscoveredPeer>,
    fresh: Vec<DiscoveredPeer>,
    limit: Option<usize>,
) -> Vec<DiscoveredPeer> {
    let mut merged: Vec<DiscoveredPeer> = Vec::new();
    // `fresh` is visited first: at equal rank it replaces `existing`. A
    // stronger source replaces any weaker one whether it arrives before or
    // after, so discovery can never displace manual/connected no matter the
    // call order. Only one stronger entry can exist because it replaces the
    // first, and an entry of the same rank as a stronger one is ignored.
    for peer in fresh
        .into_iter()
        .chain(existing)
        .filter(DiscoveredPeer::is_usable)
    {
        let key = peer.key();
        match merged.iter_mut().find(|kept| kept.key() == key) {
            Some(kept) if peer.source > kept.source => {
                let fallback_device_type = kept.device_type;
                *kept = peer;
                if kept.device_type.is_none() {
                    kept.device_type = fallback_device_type;
                }
            }
            Some(kept) => {
                if kept.device_type.is_none() {
                    kept.device_type = peer.device_type;
                }
            }
            None => merged.push(peer),
        }
    }
    merged.truncate(limit.unwrap_or(CACHE_LIMIT));
    merged
}

/// Put same-account peers first, phones before computers, and break ties deterministically.
pub fn sort_peers(peers: &mut [DiscoveredPeer]) {
    peers.sort_by(|left, right| {
        right
            .same_account
            .cmp(&left.same_account)
            .then_with(|| left.is_computer().cmp(&right.is_computer()))
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.did.cmp(&right.did))
    });
}

/// Picks the default preferred target from `peers`, always preferring phones/tablets
/// over computers when both are present.
#[must_use]
pub fn preferred_peer(peers: &[DiscoveredPeer]) -> Option<&DiscoveredPeer> {
    peers
        .iter()
        .find(|p| p.same_account && !p.is_computer())
        .or_else(|| peers.iter().find(|p| !p.is_computer()))
        .or_else(|| peers.iter().find(|p| p.same_account))
        .or_else(|| peers.first())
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
    /// Keep recent observations, then merge new observations.
    ///
    /// Within one source rank a fresh address replaces the previous one. A
    /// verified endpoint keeps its own observation time, so an ignored weaker
    /// observation cannot extend its liveness and an expired discovery result
    /// cannot take it away.
    pub fn refresh(&mut self, discovered: Vec<DiscoveredPeer>, now: f64, ttl: Option<f64>) {
        let ttl = ttl.unwrap_or(LIVE_TTL_SECS);
        let mut active: HashMap<String, (DiscoveredPeer, f64)> = HashMap::new();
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
            let key = peer.key();
            let kept = match active.remove(&key) {
                Some((mut old, old_seen)) if old.source > peer.source => {
                    if peer.device_type.is_some() {
                        old.device_type = peer.device_type;
                    }
                    (old, old_seen)
                }
                // A connected endpoint outranks a manual probe even if a user
                // retries an older manual address; manual > discovery otherwise
                // is already handled by `old.source > peer.source` above.
                Some((old, _)) => {
                    let mut updated = peer;
                    if updated.device_type.is_none() {
                        updated.device_type = old.device_type;
                    }
                    (updated, now)
                }
                None => (peer, now),
            };
            active.insert(key, kept);
        }
        for (peer, seen) in active.into_values() {
            self.last_seen.insert(peer.did.clone(), seen);
            self.peers.push(peer);
        }
        sort_peers(&mut self.peers);
    }

    /// Drops any live peer whose `ip:port` is in `unreachable_addrs`.
    pub fn forget_endpoints(&mut self, unreachable_addrs: &[String]) -> usize {
        if unreachable_addrs.is_empty() {
            return 0;
        }
        let removed_dids: Vec<String> = self
            .peers
            .iter()
            .filter(|peer| {
                unreachable_addrs
                    .iter()
                    .any(|addr| addr.trim() == peer.address())
            })
            .map(|peer| peer.did.clone())
            .collect();
        let removed = prune_unreachable_endpoints(&mut self.peers, unreachable_addrs);
        for did in removed_dids {
            self.last_seen.remove(&did);
        }
        removed
    }

    /// Drops any live peer for `did` whose IP differs from `observed_ip`.
    pub fn forget_did_if_ip_differs(&mut self, did: &str, observed_ip: &str) -> usize {
        let removed = prune_stale_did_ip(&mut self.peers, did, observed_ip);
        if removed > 0 {
            self.last_seen
                .retain(|key, _| !key.eq_ignore_ascii_case(did.trim()));
        }
        removed
    }
}

/// What the shared verified-peer overlay needs from a peer observation.
///
/// Implemented for [`DiscoveredPeer`] and for the GPUI shell's lighter
/// `Discovered` view model, so both platforms share the same merge rules.
pub trait PeerObservation: Clone {
    /// Short device ID used to match entries.
    fn peer_did(&self) -> &str;
    /// How the endpoint was obtained.
    fn peer_source(&self) -> PeerSource;
}

impl PeerObservation for DiscoveredPeer {
    fn peer_did(&self) -> &str {
        &self.did
    }

    fn peer_source(&self) -> PeerSource {
        self.source
    }
}

/// Folds a background discovery round into an already visible browser list.
///
/// Unlike [`remembered`], this keeps every discovered DID and only prevents a
/// weaker observation from displacing a stronger verified endpoint:
///
/// * An empty round keeps the previous list (discovery may be temporarily down).
/// * A stronger verified endpoint already present is kept; a conflicting weaker
///   observation for the same DID is dropped.
/// * Verified endpoints for DIDs missing from the round are appended.
/// * Unverified peers stay from the incoming round, not carried over from the
///   previous list (they age out as their observation TTL requires).
///
/// Ordering within the result is left to [`sort_peers`].
#[must_use]
pub fn overlay_verified_peers<T: PeerObservation>(discovered: Vec<T>, existing: &[T]) -> Vec<T> {
    let verified: Vec<&T> = existing
        .iter()
        .filter(|peer| !peer.peer_source().is_discovered())
        .collect();
    if discovered.is_empty() {
        return existing.to_vec();
    }
    let mut result: Vec<T> = discovered
        .into_iter()
        .filter(|peer| {
            !verified.iter().any(|trusted| {
                trusted.peer_did().eq_ignore_ascii_case(peer.peer_did())
                    && trusted.peer_source() > peer.peer_source()
            })
        })
        .collect();
    for trusted in verified {
        if result
            .iter()
            .all(|peer| !peer.peer_did().eq_ignore_ascii_case(trusted.peer_did()))
        {
            result.push(trusted.clone());
        }
    }
    result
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

/// Orders probe targets: a verified cache entry for a DID seen in mDNS first,
/// then BLE hints, then cached addresses for devices absent from mDNS. Hints
/// influence ordering only; same-account authentication remains mandatory.
#[must_use]
pub fn plan_probes(
    mdns: &[DiscoveredPeer],
    mut hints: Vec<BleHint>,
    cached: &[DiscoveredPeer],
    local_did: Option<&str>,
    local_hash: Option<&str>,
) -> ProbePlan {
    let is_local = |did: &str| local_did.is_some_and(|local| local.eq_ignore_ascii_case(did));
    hints.retain(|hint| !is_local(&hint.did));
    hints.sort_by_cached_key(|hint| {
        (
            !local_hash.is_some_and(|hash| hash.eq_ignore_ascii_case(&hint.uid_hash_hex)),
            hint.did.clone(),
        )
    });
    let mut seen: HashSet<_> = mdns.iter().map(DiscoveredPeer::address).collect();
    let known: HashSet<_> = mdns.iter().map(DiscoveredPeer::key).collect();
    let verified: Vec<_> = cached
        .iter()
        .filter(|p| !is_local(&p.did) && !p.source.is_discovered() && known.contains(&p.key()))
        .map(DiscoveredPeer::address)
        .filter(|addr| seen.insert(addr.clone()))
        .collect();
    let targets = verified
        .into_iter()
        .chain(
            hints
                .iter()
                .map(|h| format!("{}:{}", h.ip, h.port))
                .chain(
                    cached
                        .iter()
                        .filter(|p| !is_local(&p.did) && !known.contains(&p.key()))
                        .map(DiscoveredPeer::address),
                )
                .filter(|addr| seen.insert(addr.clone())),
        )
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
            device_type: None,
            source: PeerSource::Discovery,
        }
    }

    fn manual(did: &str, port: u16) -> DiscoveredPeer {
        let mut peer = peer(did, port);
        peer.source = PeerSource::Manual;
        peer
    }

    #[test]
    fn a_manual_endpoint_survives_a_later_discovery_refresh() {
        let xiaomi = manual("9160C327", 37_977);
        let mut snapshot = PeerSnapshot::default();
        snapshot.refresh(vec![xiaomi.clone()], 0.0, None);
        // mDNS re-advertises a shifted or stale port for the same DID.
        snapshot.refresh(vec![peer("9160C327", 384)], 1.0, None);
        assert_eq!(snapshot.peers, [xiaomi]);
        assert_eq!(
            snapshot.last_seen,
            HashMap::from([("9160C327".into(), 0.0)]),
            "an ignored weaker observation must not refresh liveness"
        );
        // An observation that is only discovery still expires as before.
        let before_expiry = LIVE_TTL_SECS;
        let mut snapshot = PeerSnapshot::default();
        snapshot.refresh(vec![peer("9160C327", 384)], 0.0, None);
        snapshot.refresh(vec![], before_expiry, None);
        assert_eq!(snapshot.peers.len(), 1);
        snapshot.refresh(vec![], before_expiry + 1.0, None);
        assert_eq!(snapshot.peers, Vec::new());
    }

    #[test]
    fn merged_cache_prefers_a_manual_endpoint_over_fresh_discovery() {
        let manual_peer = manual("9160C327", 37_977);
        assert_eq!(
            remembered(vec![manual_peer.clone()], vec![peer("9160c327", 384)], None).as_slice(),
            std::slice::from_ref(&manual_peer),
            "mDNS must not overwrite a confirmed manual endpoint"
        );
        // The reverse direction also keeps the verified endpoint.
        assert_eq!(
            remembered(vec![peer("9160c327", 384)], vec![manual_peer.clone()], None).as_slice(),
            std::slice::from_ref(&manual_peer)
        );
        // A connection result outranks a manual probe.
        let mut connected = peer("9160c327", 384);
        PeerSource::mark_connected(&mut connected);
        assert_eq!(
            remembered(vec![manual_peer], vec![connected.clone()], None),
            [connected]
        );
    }

    #[test]
    fn a_connected_endpoint_outranks_a_later_manual_probe() {
        let mut connected = peer("9160C327", 37_977);
        connected.source = PeerSource::Connected;
        let mut snapshot = PeerSnapshot::default();
        snapshot.refresh(vec![connected.clone()], 0.0, None);
        snapshot.refresh(vec![manual("9160C327", 38_888)], 1.0, None);
        assert_eq!(snapshot.peers, [connected.clone()]);
        // The same precedence holds when the lists are merged for the cache.
        assert_eq!(
            remembered(
                vec![connected.clone()],
                vec![manual("9160C327", 38_888)],
                None
            ),
            [connected]
        );
    }

    #[test]
    fn overlay_keeps_verified_endpoints_and_drops_conflicting_discovery() {
        let mut manual_peer = manual("9160C327", 37_977);
        manual_peer.name = "手机".into();
        let connected = DiscoveredPeer {
            source: PeerSource::Connected,
            ..manual("11223344", 38_888)
        };
        let mut other = peer("55667788", 4000);
        other.same_account = false;

        // Discovery re-advertises the verified DIDs with shifted ports plus
        // one ordinary new device. Verified entries must win both DIDs.
        let round = overlay_verified_peers(
            vec![
                peer("9160c327", 384),
                peer("11223344", 384),
                peer("55667788", 4000),
            ],
            &[manual_peer.clone(), connected.clone()],
        );
        assert_eq!(round.len(), 3);
        assert!(round.contains(&manual_peer));
        assert!(round.contains(&connected));
        assert!(round.contains(&other));

        // A verified peer that missed the round is carried forward.
        let round = overlay_verified_peers(vec![other.clone()], &[manual_peer.clone()]);
        assert_eq!(round, vec![other.clone(), manual_peer.clone()]);

        // An empty round preserves the current list unchanged.
        assert_eq!(
            overlay_verified_peers(vec![], &[manual_peer.clone(), other.clone()]),
            vec![manual_peer, other]
        );
        // A higher-trust connection observation on the same DID replaces the
        // stale manual probe rather than being dropped.
        let round = overlay_verified_peers(vec![connected.clone()], &[manual("11223344", 1)]);
        assert_eq!(round, vec![connected]);
    }

    #[test]
    fn legacy_json_without_source_decodes_as_discovery() {
        let json = r#"[{"did":"11223344","name":"X","ip":"192.0.2.5","port":1234,
            "uid_hash_hex":"0000","same_account":false}]"#;
        let peers: Vec<DiscoveredPeer> = serde_json::from_str(json).expect("legacy peer");
        assert_eq!(peers[0].source, PeerSource::Discovery);
        assert_eq!(peers[0].device_type, None);
        assert!(!peers[0].is_computer());
        // Discovery keeps the field out of new JSON, so old readers still work.
        let encoded = serde_json::to_string(&peers[0]).expect("encode");
        assert!(!encoded.contains("source"));
        assert!(!encoded.contains("device_type"));
        let mut manual_peer = peer("11223344", 1234);
        manual_peer.source = PeerSource::Manual;
        manual_peer.device_type = Some(DEVICE_TYPE_COMPUTER);
        assert!(manual_peer.is_computer());
        let encoded = serde_json::to_string(&manual_peer).expect("encode");
        assert!(encoded.contains("\"source\":\"manual\""));
        assert!(encoded.contains("\"device_type\":14"));
    }

    #[test]
    fn sort_peers_prefers_phones_over_computers_within_same_account() {
        let mut pc = peer("PC1", 60562);
        pc.name = "aaa-pc".into();
        pc.same_account = true;
        pc.device_type = Some(DEVICE_TYPE_COMPUTER);
        let mut phone = peer("PH1", 37_977);
        phone.name = "奔跑的Xiaomi 13".into();
        phone.same_account = true;
        let mut peers = vec![pc.clone(), phone.clone()];
        sort_peers(&mut peers);
        assert_eq!(peers, vec![phone, pc]);
    }

    #[test]
    fn probe_plan_includes_a_verified_endpoint_for_a_mdns_did() {
        let mdns = peer("9160C327", 384);
        let manual_peer = manual("9160C327", 37_977);
        let plan = plan_probes(&[mdns], vec![], &[manual_peer], None, None);
        assert_eq!(plan.targets, ["192.0.2.1:37977"]);
        // Without a manual entry a discovery-only run attempts nothing extra;
        // the fixed mDNS parser is what prevents the broken 384 endpoint in
        // the first place, and the selected mDNS peer itself is still shown.
        let plan = plan_probes(&[peer("9160C327", 384)], vec![], &[], None, None);
        assert_eq!(plan.targets, Vec::<String>::new());
    }

    #[test]
    fn manual_cache_entry_wins_after_two_discovery_rounds() {
        let manual_peer = manual("9160C327", 37_977);
        let cached = remembered(vec![manual_peer.clone()], vec![peer("9160C327", 384)], None);
        let plan = plan_probes(&[peer("9160C327", 384)], vec![], &cached, None, None);
        assert_eq!(plan.targets, ["192.0.2.1:37977"]);
        assert_eq!(cached, [manual_peer]);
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
    fn ttl_zero_is_a_strict_refresh_snapshot() {
        let mut snapshot = PeerSnapshot::default();
        snapshot.refresh(vec![peer("A", 1), peer("B", 2)], 0.0, None);
        snapshot.refresh(vec![peer("A", 1)], 1.0, Some(0.0));
        assert_eq!(snapshot.peers, [peer("A", 1)]);
        assert_eq!(snapshot.last_seen.keys().collect::<Vec<_>>(), ["A"]);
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

    #[test]
    fn evictable_probe_targets_drops_dhcp_moved_and_hard_unreachable_endpoints() {
        let mut old_connected = peer("9160C327", 47_759);
        old_connected.ip = "192.168.0.107".into();
        old_connected.source = PeerSource::Connected;

        let mut live_mdns = peer("9160C327", 51_234);
        live_mdns.ip = "192.168.0.106".into();

        let evicted = evictable_probe_targets(
            &["192.168.0.107:47759".into()],
            &[],
            &["probe 192.168.0.107:47759: timed out".into()],
            std::slice::from_ref(&live_mdns),
            std::slice::from_ref(&old_connected),
        );
        assert_eq!(evicted, ["192.168.0.107:47759"]);

        let evicted_down = evictable_probe_targets(
            &["192.168.0.107:47759".into()],
            &[],
            &["probe 192.168.0.107:47759: Host is down (os error 64)".into()],
            &[],
            std::slice::from_ref(&old_connected),
        );
        assert_eq!(evicted_down, ["192.168.0.107:47759"]);

        let kept = evictable_probe_targets(
            &["192.168.0.107:47759".into()],
            &[],
            &["probe 192.168.0.107:47759: timed out".into()],
            &[],
            std::slice::from_ref(&old_connected),
        );
        assert_eq!(kept, Vec::<String>::new());

        let mut alive_verified = peer("9160C327", 37_977);
        alive_verified.source = PeerSource::Connected;
        let kept_alive = evictable_probe_targets(
            &["192.0.2.1:37977".into()],
            std::slice::from_ref(&alive_verified),
            &[],
            &[peer("9160C327", 384), alive_verified.clone()],
            std::slice::from_ref(&alive_verified),
        );
        assert_eq!(kept_alive, Vec::<String>::new());

        let mut snapshot = PeerSnapshot::default();
        snapshot.refresh(vec![old_connected], 0.0, None);
        assert_eq!(
            snapshot.forget_did_if_ip_differs("9160C327", "192.168.0.106"),
            1
        );
        snapshot.refresh(vec![live_mdns.clone()], 1.0, None);
        assert_eq!(snapshot.peers, [live_mdns]);
    }

    #[test]
    fn preserves_device_type_across_merges_and_prefers_phones_over_computers() {
        let mut old_pc = peer("00192A40", 60_562);
        old_pc.name = "CAKEALSCOMPUTER".into();
        old_pc.same_account = true;
        old_pc.source = PeerSource::Connected;
        old_pc.device_type = None;

        let mut fresh_pc = old_pc.clone();
        fresh_pc.source = PeerSource::Discovery;
        fresh_pc.device_type = Some(DEVICE_TYPE_OTHER_PC);

        let mut phone = peer("9160C327", 47_759);
        phone.name = "Xiaomi 16".into();
        phone.same_account = true;
        phone.device_type = None;

        let merged = remembered(vec![old_pc.clone()], vec![fresh_pc.clone()], None);
        assert_eq!(merged[0].device_type, Some(DEVICE_TYPE_OTHER_PC));
        assert!(merged[0].is_computer());

        let mut snapshot = PeerSnapshot::default();
        snapshot.refresh(vec![old_pc, phone.clone()], 0.0, None);
        snapshot.refresh(vec![fresh_pc, phone.clone()], 1.0, None);
        assert_eq!(snapshot.peers[0].did, "9160C327");
        assert_eq!(snapshot.peers[1].did, "00192A40");
        assert!(snapshot.peers[1].is_computer());
        assert_eq!(
            preferred_peer(&snapshot.peers).map(|p| p.did.as_str()),
            Some("9160C327")
        );
    }
}
