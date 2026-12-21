//! Echo-safe clipboard synchronization bridge.
//!
//! Tracks SHA-256 digests of the last seen local pasteboard text and the last
//! remote text applied locally, preventing infinite echo loops and filtering
//! sensitive (password manager / transient) pasteboard entries.

use std::io;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::codec::{BroadcastMessage, ClipPacket, CodecError};
use crate::pasteboard::Pasteboard;

/// Error from the clipboard synchronization bridge.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    /// Pasteboard I/O error.
    #[error("pasteboard I/O: {0}")]
    Io(#[from] io::Error),
    /// Wire codec error.
    #[error(transparent)]
    Codec(#[from] CodecError),
}

/// One chance to repair a cross-device clipboard replay. Only a digest of
/// the previous content is kept, and a new user copy cancels the repair.
struct RecentPhoneWrite {
    previous: [u8; 32],
    text: String,
    until: Instant,
}

/// Stateful bridge between a local [`Pasteboard`] and `universalClipboard` packets.
pub struct ClipboardBridge<P> {
    local_did: String,
    pasteboard: P,
    next_seq: u64,
    last_digest: Option<[u8; 32]>,
    recent: Option<RecentPhoneWrite>,
}

impl<P: Pasteboard> ClipboardBridge<P> {
    /// Initializes the bridge and snapshots the current pasteboard so startup
    /// does not immediately broadcast stale pre-existing clipboard contents.
    pub fn new(local_did: impl Into<String>, pasteboard: P) -> io::Result<Self> {
        let initial = pasteboard
            .read_text()?
            .filter(|t| !t.is_empty())
            .map(|t| sha256(t.as_bytes()));
        Ok(Self {
            local_did: local_did.into(),
            pasteboard,
            next_seq: 1,
            last_digest: initial,
            recent: None,
        })
    }

    /// Initializes the bridge without failing if the system clipboard is
    /// temporarily locked by another application (common on Windows during
    /// startup when RDP, a browser, or a clipboard manager holds `OpenClipboard`).
    #[must_use]
    pub fn new_best_effort(local_did: impl Into<String>, pasteboard: P) -> Self {
        let initial = pasteboard
            .read_text()
            .ok()
            .flatten()
            .filter(|t| !t.is_empty())
            .map(|t| sha256(t.as_bytes()));
        Self {
            local_did: local_did.into(),
            pasteboard,
            next_seq: 1,
            last_digest: initial,
            recent: None,
        }
    }

    /// Borrows the underlying pasteboard.
    #[must_use]
    pub const fn pasteboard(&self) -> &P {
        &self.pasteboard
    }

    /// Checks whether local clipboard text changed and returns a [`ClipPacket`]
    /// to send to connected peers.
    ///
    /// Returns `Ok(None)` when the clipboard is unchanged, empty, echoes the
    /// last remote write, or carries a concealed/transient marker.
    pub fn poll_local(&mut self) -> io::Result<Option<ClipPacket>> {
        if self
            .recent
            .as_ref()
            .is_some_and(|w| Instant::now() >= w.until)
        {
            self.recent = None;
        }
        let Some(text) = self.pasteboard.read_text()? else {
            self.recent = None;
            return Ok(None);
        };
        if text.is_empty() {
            self.recent = None;
            return Ok(None);
        }
        let digest = sha256(text.as_bytes());
        if self.last_digest == Some(digest) {
            return Ok(None);
        }
        let recent = self.recent.take();
        if self.pasteboard.is_sensitive() {
            self.last_digest = Some(digest);
            return Ok(None);
        }
        if let Some(write) = recent
            && write.previous == digest
            && Instant::now() < write.until
            && self.pasteboard.restore_replayed_text(&text, &write.text)?
        {
            // Keep the phone digest. Do not send the replay back to peers.
            return Ok(None);
        }
        Ok(Some(self.build_local_packet(&text, digest)))
    }

    /// Encodes a host-supplied local clipboard text into a [`ClipPacket`] while
    /// maintaining SHA-256 deduplication and incrementing `sequence_id` (`1..=127`).
    ///
    /// Used when the host application (e.g. Swift `NSPasteboard.general`) observes
    /// clipboard changes in-process without spawning `pbpaste` / `osascript`.
    pub fn push_local_text(&mut self, text: &str) -> Option<ClipPacket> {
        if text.is_empty() {
            return None;
        }
        let digest = sha256(text.as_bytes());
        if self.last_digest == Some(digest) {
            return None;
        }
        Some(self.build_local_packet(text, digest))
    }

    fn build_local_packet(&mut self, text: &str, digest: [u8; 32]) -> ClipPacket {
        self.recent = None;
        self.last_digest = Some(digest);
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        let seq_id = u8::try_from(((seq - 1) % 127) + 1).unwrap_or(1);
        let broadcast = BroadcastMessage::from_text_with_sequence(text, seq_id);
        let (base, extend) = broadcast.encode();
        let full_text = broadcast.needs_channel_pull.then(|| text.to_owned());
        ClipPacket {
            sequence: seq,
            source_did: self.local_did.clone(),
            base,
            extend,
            full_text,
        }
    }

    /// Applies an incoming remote [`ClipPacket`] to the local pasteboard.
    ///
    /// Returns `Ok(Some(text))` when new text was written locally, or `Ok(None)`
    /// when the packet originated from ourselves or duplicates the current text.
    pub fn apply_remote_packet(
        &mut self,
        packet: &ClipPacket,
    ) -> Result<Option<String>, SyncError> {
        if !packet.source_did.is_empty() && packet.source_did.eq_ignore_ascii_case(&self.local_did)
        {
            return Ok(None);
        }
        let text = if let Some(full) = &packet.full_text {
            full.clone()
        } else {
            let broadcast = BroadcastMessage::decode(&packet.base, &packet.extend)?;
            broadcast.preferred_text()?
        };
        self.apply_remote_text(&text)
    }

    /// Applies a raw `BroadcastCodec` `(base, extend)` pair received from a topic broadcast.
    pub fn apply_remote_broadcast(
        &mut self,
        base: &[u8],
        extend: &[u8],
    ) -> Result<Option<String>, SyncError> {
        let broadcast = BroadcastMessage::decode(base, extend)?;
        let text = broadcast.preferred_text()?;
        self.apply_remote_text(&text)
    }

    /// Writes `text` to the local pasteboard with the platform's local-only
    /// marker (when supported) and records its SHA-256 digest so subsequent
    /// local polling will not echo it back to connected peers.
    pub fn apply_local_text_without_echo(&mut self, text: &str) -> Result<bool, SyncError> {
        if text.is_empty() {
            return Ok(false);
        }
        let digest = sha256(text.as_bytes());
        if self.last_digest == Some(digest) && self.pasteboard.still_contains(text) {
            return Ok(false);
        }
        self.recent = None;
        self.pasteboard.write_text_local_only(text)?;
        self.last_digest = Some(digest);
        Ok(true)
    }

    fn apply_remote_text(&mut self, text: &str) -> Result<Option<String>, SyncError> {
        if text.is_empty() {
            return Ok(None);
        }
        let digest = sha256(text.as_bytes());
        if self.last_digest == Some(digest) && self.pasteboard.still_contains(text) {
            return Ok(None);
        }
        self.pasteboard.write_text(text)?;
        self.recent = self
            .last_digest
            .filter(|old| cfg!(windows) && *old != digest)
            .map(|previous| RecentPhoneWrite {
                previous,
                text: text.to_owned(),
                until: Instant::now() + Duration::from_millis(1000),
            });
        self.last_digest = Some(digest);
        Ok(Some(text.to_owned()))
    }
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pasteboard::MemoryPasteboard;

    #[cfg(windows)]
    #[test]
    fn restores_only_the_previous_text_once_and_leaves_new_user_copies_alone() {
        struct Replaying(MemoryPasteboard);
        impl Pasteboard for Replaying {
            fn read_text(&self) -> io::Result<Option<String>> {
                self.0.read_text()
            }
            fn write_text(&self, text: &str) -> io::Result<()> {
                self.0.write_text(text)
            }
            fn is_sensitive(&self) -> bool {
                self.0.is_sensitive()
            }
            fn restore_replayed_text(&self, previous: &str, received: &str) -> io::Result<bool> {
                assert_eq!(self.read_text()?.as_deref(), Some(previous));
                self.write_text(received)?;
                Ok(true)
            }
        }
        let pb = Replaying(MemoryPasteboard::new());
        pb.write_text("old").unwrap();
        let mut bridge = ClipboardBridge::new("desktop", pb).unwrap();
        bridge.apply_remote_text("phone").unwrap();
        assert!(bridge.poll_local().unwrap().is_none());
        bridge.pasteboard().write_text("old").unwrap();
        assert!(bridge.poll_local().unwrap().is_none());
        assert_eq!(
            bridge.pasteboard().read_text().unwrap().as_deref(),
            Some("phone")
        );
        assert!(bridge.poll_local().unwrap().is_none());
        bridge.pasteboard().write_text("old").unwrap();
        assert!(bridge.poll_local().unwrap().is_some());
        bridge.apply_remote_text("phone2").unwrap();
        bridge.pasteboard().write_text("new").unwrap();
        assert_eq!(
            bridge
                .poll_local()
                .unwrap()
                .unwrap()
                .plain_text()
                .as_deref(),
            Some("new")
        );
        bridge.apply_remote_text("phone3").unwrap();
        bridge.recent.as_mut().unwrap().until = Instant::now();
        bridge.pasteboard().write_text("new").unwrap();
        assert!(bridge.poll_local().unwrap().is_some());
        bridge.apply_remote_text("phone4").unwrap();
        bridge.pasteboard().0.set(Some("new"), true);
        assert!(bridge.poll_local().unwrap().is_none());
        assert_eq!(
            bridge.pasteboard().read_text().unwrap().as_deref(),
            Some("new")
        );
        bridge.apply_local_text_without_echo("123456").unwrap();
        assert!(bridge.recent.is_none());
    }

    #[test]
    fn repeated_phone_copy_restores_replaced_or_cleared_clipboard_without_echo() {
        let mut bridge = ClipboardBridge::new("desktop", MemoryPasteboard::new()).unwrap();
        for replacement in [None, Some("other text"), Some("")] {
            bridge.pasteboard().set(replacement, false);
            assert!(bridge.apply_remote_text("phone").unwrap().is_some());
            assert!(bridge.apply_remote_text("phone").unwrap().is_none());
            assert!(bridge.poll_local().unwrap().is_none());
        }
        assert!(bridge.apply_local_text_without_echo("123456").unwrap());
        bridge.pasteboard().set(None, false);
        assert!(bridge.apply_local_text_without_echo("123456").unwrap());
        assert!(bridge.poll_local().unwrap().is_none());
    }

    #[test]
    fn skips_stale_initial_content_and_suppresses_echo_loops() {
        let pb = MemoryPasteboard::new();
        pb.set(Some("pre-existing"), false);
        let mut mac = ClipboardBridge::new("0F1E2D3C", pb).unwrap();

        // Stale content on startup is not broadcast.
        assert_eq!(mac.poll_local().unwrap(), None);

        // User copies a password -> sensitive -> suppressed!
        mac.pasteboard().set(Some("hunter2-secret"), true);
        assert_eq!(mac.poll_local().unwrap(), None);

        // User copies normal text -> broadcast!
        mac.pasteboard().set(Some("https://xiaomi.com"), false);
        let pkt = mac.poll_local().unwrap().unwrap();
        assert_eq!(pkt.sequence, 1);
        assert_eq!(pkt.source_did, "0F1E2D3C");
        assert_eq!(pkt.full_text, None);
        // Second poll with same text -> no duplicate!
        assert_eq!(mac.poll_local().unwrap(), None);

        // Remote peer receives it and applies locally without echoing back!
        let peer_pb = MemoryPasteboard::new();
        let mut peer = ClipboardBridge::new("1A2B3C4D", peer_pb).unwrap();
        assert_eq!(
            peer.apply_remote_packet(&pkt).unwrap(),
            Some("https://xiaomi.com".to_owned())
        );
        assert_eq!(
            peer.pasteboard().read_text().unwrap(),
            Some("https://xiaomi.com".to_owned())
        );
        // Peer polling immediately after applying remote write must NOT echo back!
        assert_eq!(peer.poll_local().unwrap(), None);

        // Large text (> 3072B) carries needs_channel_pull=true + full_text on direct channel.
        let large = "长文本测试".repeat(400);
        peer.pasteboard().set(Some(&large), false);
        let big_pkt = peer.poll_local().unwrap().unwrap();
        assert!(big_pkt.full_text.is_some());
        assert_eq!(
            mac.apply_remote_packet(&big_pkt).unwrap(),
            Some(large.clone())
        );
        assert_eq!(mac.poll_local().unwrap(), None);
    }

    #[test]
    fn consecutive_local_copies_increment_sequence_id_and_push_suppresses_echo() {
        use crate::pasteboard::NoopPasteboard;

        let pb = MemoryPasteboard::new();
        let mut bridge = ClipboardBridge::new("53CA9587", pb).unwrap();

        let mut seq_ids = Vec::new();
        for text in ["copy one", "copy two", "copy three"] {
            bridge.pasteboard().set(Some(text), false);
            let pkt = bridge.poll_local().unwrap().unwrap();
            seq_ids.push(pkt.base[0] >> 1);
        }
        assert_eq!(seq_ids, vec![1, 2, 3]);

        // NoopPasteboard + push_local_text: external clipboard changes work and remote writes suppress echo.
        let mut external = ClipboardBridge::new("53CA9587", NoopPasteboard::new()).unwrap();
        let pkt1 = external.push_local_text("first host copy").unwrap();
        assert_eq!(pkt1.base[0] >> 1, 1);
        assert_eq!(external.push_local_text("first host copy"), None);
        let pkt2 = external.push_local_text("second host copy").unwrap();
        assert_eq!(pkt2.base[0] >> 1, 2);

        let remote_msg = BroadcastMessage::from_text_with_sequence("from xiaomi", 9);
        let (base, extend) = remote_msg.encode();
        assert_eq!(
            external.apply_remote_broadcast(&base, &extend).unwrap(),
            Some("from xiaomi".to_owned())
        );
        // Echo of remote text must be ignored.
        assert_eq!(external.push_local_text("from xiaomi"), None);
    }
}
