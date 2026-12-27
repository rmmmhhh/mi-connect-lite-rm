//! Clipboard connection scheduling shared by every client.
//!
//! Hosts own system clipboard access and timers. The choices about when a retry
//! is allowed and how failures move the backoff window live here so the macOS
//! and Windows clients cannot drift apart.

use serde::{Deserialize, Serialize};

/// First wait after a failed clipboard connection, in seconds.
pub const INITIAL_BACKOFF_SECS: f64 = 8.0;
/// Upper bound for the exponential retry window, in seconds.
pub const MAX_BACKOFF_SECS: f64 = 60.0;
/// Backoff after the peer disconnects, in seconds.
pub const PEER_DISCONNECTED_BACKOFF_SECS: f64 = 3.0;
/// Wait after a peer disconnects, in seconds.
pub const PEER_DISCONNECTED_DELAY_SECS: f64 = 2.0;
/// Wait after a mirror session closes before clipboard sync may resume.
pub const RESUME_AFTER_MIRROR_DELAY_SECS: f64 = 1.0;

/// Retry state after the last clipboard connection attempt.
///
/// `next_retry_at` is on the same caller-owned clock as every `now` argument,
/// using seconds. Clients may use a monotonic clock or a wall clock as long as
/// both values use the same clock.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardRetryState {
    /// Delay to use for the next failed attempt.
    pub backoff_secs: f64,
    /// Earliest time at which automatic connection may try again.
    pub next_retry_at: f64,
}

impl Default for ClipboardRetryState {
    fn default() -> Self {
        Self {
            backoff_secs: INITIAL_BACKOFF_SECS,
            next_retry_at: 0.0,
        }
    }
}

/// Something that changes the clipboard retry state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClipboardRetryEvent {
    /// A new service instance started; retry immediately with a fresh window.
    ServiceStarted,
    /// The clipboard connection succeeded; reset the next wait to its minimum.
    ConnectSucceeded,
    /// The clipboard connection failed; wait, then double the next wait.
    ConnectFailed,
    /// The peer dropped the link; use the shorter disconnect schedule.
    PeerDisconnected,
    /// A mirror session closed; allow clipboard sync to resume shortly.
    ResumeAfterMirror,
    /// The user explicitly requested a connection; forget the backoff window.
    ManualConnect,
}

/// Which enabled feature wants a clipboard-capable mesh connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConnectionDemand {
    /// Neither clipboard sync nor notification sync is enabled.
    None,
    /// Only clipboard sync is enabled.
    ClipboardOnly,
    /// Only notification sync is enabled.
    NotificationOnly,
    /// Both clipboard sync and notification sync are enabled.
    Both,
}

impl ConnectionDemand {
    /// Whether at least one enabled feature needs the mesh connection.
    #[must_use]
    pub fn wants_connection(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// State of the clipboard connect attempt controlled by the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionAttempt {
    /// A clipboard connection request is already in flight.
    pub connecting: bool,
    /// The user explicitly disconnected clipboard sync.
    pub user_disconnected: bool,
}

/// Account prerequisites for automatic clipboard connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountPrerequisites {
    /// The selected device uses account authentication.
    pub use_account: bool,
    /// The account certificate is enrolled.
    pub cert_enrolled: bool,
}

/// What the service currently reports about its mesh link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceLinkState {
    /// The service reports an active clipboard channel.
    pub clipboard_active: bool,
    /// The service reports a synced mesh connection.
    pub mesh_synced: bool,
}

/// State the host feeds into the automatic-connect decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoConnectConditions {
    /// Enabled features that would use the connection.
    pub connection_demand: ConnectionDemand,
    /// The native service is running.
    pub service_running: bool,
    /// A mirror session is currently open.
    pub mirror_open: bool,
    /// Client-side connection attempt state.
    pub attempt: ConnectionAttempt,
    /// Account prerequisites.
    pub account: AccountPrerequisites,
    /// Service-reported link state.
    pub service_link: ServiceLinkState,
}

impl ClipboardRetryState {
    /// Apply an event at `now` (same clock as [`Self::next_retry_at`]).
    pub fn apply(&mut self, event: ClipboardRetryEvent, now: f64) {
        match event {
            ClipboardRetryEvent::ServiceStarted => {
                *self = Self::default();
            }
            ClipboardRetryEvent::ConnectSucceeded | ClipboardRetryEvent::ManualConnect => {
                self.backoff_secs = INITIAL_BACKOFF_SECS;
            }
            ClipboardRetryEvent::ConnectFailed => {
                self.next_retry_at = now + self.backoff_secs;
                self.backoff_secs = (self.backoff_secs * 2.0).min(MAX_BACKOFF_SECS);
            }
            ClipboardRetryEvent::PeerDisconnected => {
                self.backoff_secs = PEER_DISCONNECTED_BACKOFF_SECS;
                self.next_retry_at = now + PEER_DISCONNECTED_DELAY_SECS;
            }
            ClipboardRetryEvent::ResumeAfterMirror => {
                self.next_retry_at = now + RESUME_AFTER_MIRROR_DELAY_SECS;
            }
        }
    }
}

/// Whether automatic clipboard connection may be attempted right now.
///
/// The order is deliberate: cheapest and most user-visible gates come first.
#[must_use]
pub fn should_auto_connect(
    retry: &ClipboardRetryState,
    conditions: &AutoConnectConditions,
    now: f64,
) -> bool {
    conditions.connection_demand.wants_connection()
        && conditions.service_running
        && !conditions.mirror_open
        && !conditions.attempt.connecting
        && !conditions.attempt.user_disconnected
        && conditions.account.use_account
        && conditions.account.cert_enrolled
        && !conditions.service_link.clipboard_active
        && !conditions.service_link.mesh_synced
        && now >= retry.next_retry_at
}

/// Independent deadlines for devices sharing one local clipboard.
#[derive(Default)]
pub struct MeshGroup {
    /// Normalized device IDs confirmed by the receiver.
    pub active: std::collections::BTreeSet<String>,
    /// Monotonic handshake start times per device.
    pub pending: std::collections::BTreeMap<String, f64>,
    /// Retry schedules for offline devices.
    pub retries: std::collections::BTreeMap<String, ClipboardRetryState>,
}

impl MeshGroup {
    /// A slow device must never block an unrelated connection.
    #[must_use]
    pub fn ready(&self, id: &str, now: f64) -> bool {
        let id = id.to_ascii_uppercase();
        !self.active.contains(&id)
            && !self.pending.contains_key(&id)
            && self
                .retries
                .get(&id)
                .is_none_or(|state| now >= state.next_retry_at)
    }
    /// Record a confirmed connection, independent of reply order.
    pub fn synced(&mut self, id: &str) {
        let id = id.to_ascii_uppercase();
        self.pending.remove(&id);
        self.retries.remove(&id);
        if !id.is_empty() {
            self.active.insert(id);
        }
    }
    /// Only the device that actually went away needs to reconnect.
    pub fn lost(&mut self, id: &str, now: f64) {
        let id = id.to_ascii_uppercase();
        if self.active.remove(&id) {
            self.retries
                .entry(id)
                .or_default()
                .apply(ClipboardRetryEvent::PeerDisconnected, now);
        }
    }
    /// Expire unanswered Hello messages without closing healthy links.
    pub fn expire(&mut self, now: f64) -> Vec<String> {
        let mut expired = Vec::new();
        self.pending.retain(|id, start| {
            if now - *start < 8.0 {
                return true;
            }
            self.retries
                .entry(id.clone())
                .or_default()
                .apply(ClipboardRetryEvent::ConnectFailed, now);
            expired.push(id.clone());
            false
        });
        expired
    }
}

/// Canonical macOS pasteboard UTI markers indicating concealed passwords,
/// transient entries, or remote-origin clipboard items that must never be
/// broadcast outward.
pub const SENSITIVE_PASTEBOARD_TYPES: &[&str] = &[
    "org.nspasteboard.ConcealedType",
    "org.nspasteboard.TransientType",
    "org.nspasteboard.AutoGeneratedType",
    "com.xiaomi.universalClipData",
    "com.agilebits.onepassword",
];

/// Returns `true` when any pasteboard type identifier in `types` marks
/// sensitive, transient, or already-remote clipboard content.
#[must_use]
pub fn has_sensitive_pasteboard_type<S: AsRef<str>>(types: &[S]) -> bool {
    types
        .iter()
        .any(|item| SENSITIVE_PASTEBOARD_TYPES.contains(&item.as_ref().trim()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn independent_mesh_retry_does_not_drop_live_devices() {
        let mut group = super::MeshGroup::default();
        for id in ["A", "B", "C"] {
            group.pending.insert(id.to_owned(), 0.0);
        }
        group.synced("c");
        group.synced("A");
        assert_eq!(group.expire(8.1), ["B"]);
        assert!(!group.ready("B", 8.2));
        assert!(group.ready("B", 200.0));
        group.lost("a", 9.0);
        assert!(group.active.contains("C"));
        assert!(!group.ready("C", 200.0));
    }

    use super::*;

    #[test]
    fn failure_waits_with_current_delay_then_doubles_up_to_the_cap() {
        let mut state = ClipboardRetryState::default();
        state.apply(ClipboardRetryEvent::ConnectFailed, 100.0);
        assert_eq!(state.next_retry_at, 108.0);
        assert_eq!(state.backoff_secs, 16.0);

        for expected_wait in [16.0, 32.0, 60.0, 60.0] {
            let now = state.next_retry_at;
            state.apply(ClipboardRetryEvent::ConnectFailed, now);
            assert_eq!(state.next_retry_at, now + expected_wait);
        }
    }

    #[test]
    fn success_and_manual_connect_reset_backoff_but_do_not_abort_a_wait() {
        let mut state = ClipboardRetryState {
            backoff_secs: 32.0,
            next_retry_at: 500.0,
        };
        state.apply(ClipboardRetryEvent::ConnectSucceeded, 100.0);
        assert_eq!(state.backoff_secs, INITIAL_BACKOFF_SECS);
        assert_eq!(state.next_retry_at, 500.0);

        state.apply(ClipboardRetryEvent::ManualConnect, 200.0);
        assert_eq!(state.backoff_secs, INITIAL_BACKOFF_SECS);
        assert_eq!(state.next_retry_at, 500.0);
    }

    #[test]
    fn service_start_and_peer_disconnect_use_their_own_schedule() {
        let mut state = ClipboardRetryState {
            backoff_secs: 60.0,
            next_retry_at: 500.0,
        };
        state.apply(ClipboardRetryEvent::PeerDisconnected, 10.0);
        assert_eq!(state.backoff_secs, 3.0);
        assert_eq!(state.next_retry_at, 12.0);

        state.apply(ClipboardRetryEvent::ServiceStarted, 20.0);
        assert_eq!(state, ClipboardRetryState::default());
    }

    #[test]
    fn mirror_resume_waits_one_second() {
        let mut state = ClipboardRetryState::default();
        state.apply(ClipboardRetryEvent::ResumeAfterMirror, 9.0);
        assert_eq!(state.next_retry_at, 10.0);
        assert!(!should_auto_connect(&state, &ready_conditions(), 9.5));
        assert!(should_auto_connect(&state, &ready_conditions(), 10.0));
    }

    fn ready_conditions() -> AutoConnectConditions {
        AutoConnectConditions {
            connection_demand: ConnectionDemand::ClipboardOnly,
            service_running: true,
            mirror_open: false,
            attempt: ConnectionAttempt {
                connecting: false,
                user_disconnected: false,
            },
            account: AccountPrerequisites {
                use_account: true,
                cert_enrolled: true,
            },
            service_link: ServiceLinkState {
                clipboard_active: false,
                mesh_synced: false,
            },
        }
    }

    #[test]
    fn auto_connect_blocks_in_flight_backoff_and_user_disconnect() {
        let conditions = ready_conditions();
        assert!(should_auto_connect(
            &ClipboardRetryState::default(),
            &conditions,
            1.0
        ));

        for changed in [
            AutoConnectConditions {
                connection_demand: ConnectionDemand::None,
                ..conditions
            },
            AutoConnectConditions {
                mirror_open: true,
                ..conditions
            },
            AutoConnectConditions {
                attempt: ConnectionAttempt {
                    user_disconnected: true,
                    ..conditions.attempt
                },
                ..conditions
            },
            AutoConnectConditions {
                service_link: ServiceLinkState {
                    clipboard_active: true,
                    ..conditions.service_link
                },
                ..conditions
            },
        ] {
            assert!(!should_auto_connect(
                &ClipboardRetryState::default(),
                &changed,
                1.0
            ));
        }

        let mut state = ClipboardRetryState::default();
        state.apply(ClipboardRetryEvent::ConnectFailed, 1.0);
        assert!(!should_auto_connect(&state, &conditions, 8.9));
        assert!(should_auto_connect(&state, &conditions, 9.0));
    }

    #[test]
    fn notification_sync_alone_can_drive_the_connection() {
        let conditions = AutoConnectConditions {
            connection_demand: ConnectionDemand::NotificationOnly,
            ..ready_conditions()
        };
        assert!(should_auto_connect(
            &ClipboardRetryState::default(),
            &conditions,
            1.0
        ));
    }

    #[test]
    fn sensitive_pasteboard_type_filter_matches_canonical_markers() {
        assert!(has_sensitive_pasteboard_type(&[
            "public.utf8-plain-text",
            "org.nspasteboard.ConcealedType"
        ]));
        assert!(has_sensitive_pasteboard_type(&[
            "com.xiaomi.universalClipData"
        ]));
        assert!(!has_sensitive_pasteboard_type(&[
            "public.utf8-plain-text",
            "public.html"
        ]));
    }
}
