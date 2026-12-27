//! `LiveScreen` (`duo.screen.*`) wire framing and Protobuf codecs.
//!
//! Each control-plane message sent inside a Lyra secondary service channel
//! (`ChannelPayload::Bytes` or `ChannelPayload::Message`) is prefixed with a
//! 5-byte envelope:
//!
//! ```text
//! [0]    u8      message type id (MSG_*)
//! [1..5] u32 LE  protobuf payload length
//! [5..]  [u8]    protobuf payload
//! ```

use mc_proto::pb::{self, DecodedField, Encoder, Field, PbError, decode_varint};

/// Same-account service supplying the phone's recent tasks.
pub const SERVICE_RECENT_APPS: &str = "com.xiaomi.mirror:RecentApps";
/// Query and response envelope for `duo.screen.ProtoRecentApps`.
pub const MSG_RECENT_APPS: u8 = 72;

/// Application metadata returned by the phone, in recent-task order.
#[derive(Debug, PartialEq, Eq)]
pub struct RecentApp {
    /// User-visible application label.
    pub name: String,
    /// Android package identifier.
    pub package: String,
    /// Optional encoded application image.
    pub icon: Vec<u8>,
}

/// Pair the parallel Data (label) and File (package, icon) arrays by index.
pub fn recent_apps(body: &[u8]) -> Result<Vec<RecentApp>, PbError> {
    let root = decode_pb_lenient(body)?;
    let Some(payload) = pb::bytes(&root, 1) else {
        return Ok(Vec::new());
    };
    let clip = decode_pb_lenient(payload)?;
    let entries = |number| {
        clip.iter().filter_map(move |field| match &field.value {
            Field::Bytes(bytes) if field.number == number => Some(bytes.as_slice()),
            _ => None,
        })
    };
    let mut apps: Vec<RecentApp> = Vec::new();
    for (file, data) in entries(2).zip(entries(3)) {
        let fields = decode_pb_lenient(file)?;
        let Some(package) = pb::text(&fields, 2) else {
            continue;
        };
        if package.is_empty() || apps.iter().any(|app| app.package == package) {
            continue;
        }
        let name = pb::text(&decode_pb_lenient(data)?, 2)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| package.clone());
        let icon = pb::bytes(&fields, 4).unwrap_or_default().to_vec();
        apps.push(RecentApp {
            name,
            package,
            icon,
        });
    }
    Ok(apps)
}

/// Lyra service name for Xiaomi `PhoneMirror` / `LiveScreen`.
pub const SERVICE_MIRROR_CAST: &str = "com.xiaomi.mirror:cast";

/// Primary Lyra synergy channel service name used by `LiveScreen` drag-and-drop file transfer.
pub const SERVICE_MIRROR_SYNERGY: &str = "com.xiaomi.mirror:synergy";

/// Alternate synergy service name observed alongside `com.xiaomi.mirror:cast`.
pub const SERVICE_PC_SYNERGY: &str = "pcmanager:synergy";

/// Capability bitmask (`GenServiceDdata`) advertised on mirror/synergy services in `00150323`.
pub const SYNERGY_SERVICE_DATA: [u8; 4] = [0x09, 0x5d, 0xa0, 0x45];

/// Lyra service name for Xiaomi `MiTrustService` cross-device biometric unlock.
pub const SERVICE_TRUST_SERVICE: &str = "com.xiaomi.trustservice:mitrustservice";

/// Wire message type ID for `duo.screen.ProtoMouse`.
pub const MSG_MOUSE: u8 = 3;
/// Wire message type ID for `duo.screen.ProtoKeyboard`.
pub const MSG_KEYBOARD: u8 = 4;
/// Wire message type ID for `duo.screen.ProtoScreenConfigurationChanged`.
pub const MSG_SCREEN_CONFIG_CHANGED: u8 = 5;
/// Wire message type ID for `duo.screen.ProtoInputState`.
pub const MSG_INPUT_STATE: u8 = 6;
/// Wire message type ID for `duo.screen.ProtoDrag`.
pub const MSG_DRAG: u8 = 8;
/// Wire message type ID for `duo.screen.ProtoCommand`.
pub const MSG_COMMAND: u8 = 9;
/// Wire message type ID for `duo.screen.ProtoScreenAction`.
pub const MSG_SCREEN_ACTION: u8 = 12;
/// Wire message type ID for `duo.screen.ProtoClipboard`.
pub const MSG_CLIPBOARD: u8 = 13;
/// Wire message type ID for `duo.screen.ProtoValueChanged`.
pub const MSG_VALUE_CHANGED: u8 = 15;
/// Wire message type ID for `duo.screen.ProtoSimpleEvent`.
pub const MSG_SIMPLE_EVENT: u8 = 18;
/// Wire message type ID for `duo.screen.ProtoFinger`.
pub const MSG_FINGER: u8 = 34;
/// Wire message type ID for `duo.screen.ProtoScreenPermission`.
pub const MSG_SCREEN_PERMISSION: u8 = 56;
/// Wire message type ID for `duo.screen.RequestAppScreen`.
pub const MSG_REQUEST_APP_SCREEN: u8 = 62;
/// Wire message type ID for `duo.screen.Trust`.
pub const MSG_TRUST: u8 = 68;
/// Wire message type ID for `duo.screen.ProtoMirrorSettingStatus`.
pub const MSG_MIRROR_SETTING_STATUS: u8 = 69;

/// Error decoding a `LiveScreen` envelope or protobuf payload.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    /// Envelope has fewer than 5 bytes or truncated payload.
    #[error("truncated LiveScreen envelope")]
    Truncated,
    /// Inner protobuf failed to parse.
    #[error("protobuf decode error: {0}")]
    Protobuf(#[from] PbError),
}

/// Wraps a serialized `duo.screen.*` protobuf payload with the 5-byte header.
#[must_use]
pub fn encode_envelope(msg_type: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(msg_type);
    let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Unwraps a 5-byte `LiveScreen` channel envelope into `(msg_type, payload)`.
pub fn decode_envelope(raw: &[u8]) -> Result<(u8, &[u8]), WireError> {
    if raw.len() < 5 {
        return Err(WireError::Truncated);
    }
    let len = usize::try_from(u32::from_le_bytes([raw[1], raw[2], raw[3], raw[4]]))
        .map_err(|_| WireError::Truncated)?;
    let end = 5_usize.checked_add(len).ok_or(WireError::Truncated)?;
    if raw.len() < end {
        return Err(WireError::Truncated);
    }
    Ok((raw[0], &raw[5..end]))
}

/// Decodes a protobuf message while skipping 32-bit/64-bit fixed wire types
/// that `mc_proto::pb::decode` rejects.
pub fn decode_pb_lenient(input: &[u8]) -> Result<Vec<DecodedField>, PbError> {
    let mut fields = Vec::new();
    let mut offset = 0;
    while offset < input.len() {
        let (key, used) = decode_varint(&input[offset..])?;
        offset += used;
        let wire_type = (key & 0x07) as u8;
        let number = u32::try_from(key >> 3).map_err(|_| PbError::VarintTooLong)?;
        match wire_type {
            0 => {
                let (value, used) = decode_varint(&input[offset..])?;
                offset += used;
                fields.push(DecodedField {
                    number,
                    value: Field::Varint(value),
                });
            }
            1 => {
                offset = offset.checked_add(8).ok_or(PbError::Truncated)?;
                if offset > input.len() {
                    return Err(PbError::Truncated);
                }
            }
            2 => {
                let (length, used) = decode_varint(&input[offset..])?;
                offset += used;
                let length = usize::try_from(length).map_err(|_| PbError::LengthOverrun)?;
                let end = offset.checked_add(length).ok_or(PbError::LengthOverrun)?;
                if end > input.len() {
                    return Err(PbError::LengthOverrun);
                }
                fields.push(DecodedField {
                    number,
                    value: Field::Bytes(input[offset..end].to_vec()),
                });
                offset = end;
            }
            5 => {
                offset = offset.checked_add(4).ok_or(PbError::Truncated)?;
                if offset > input.len() {
                    return Err(PbError::Truncated);
                }
            }
            other => return Err(PbError::UnsupportedWireType(other)),
        }
    }
    Ok(fields)
}

fn encode_i32(enc: &mut Encoder, field: u32, value: i32) {
    #[allow(clippy::cast_sign_loss)]
    enc.varint(field, i64::from(value) as u64);
}

#[must_use]
fn varint_i32(fields: &[DecodedField], number: u32) -> Option<i32> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    pb::varint(fields, number).map(|v| v as i32)
}

#[must_use]
fn varint_u32(fields: &[DecodedField], number: u32) -> Option<u32> {
    pb::varint(fields, number).and_then(|v| u32::try_from(v).ok())
}

/// Window layout mode in `duo.screen.RequestAppScreen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum WindowType {
    /// Mirror the phone's full main display.
    PhoneFullScreen = 0,
    /// Open app in parallel sub-screen mode.
    ParallelScreen = 1,
    /// Open app in a floating window.
    Window = 2,
}

/// Display orientation in `duo.screen.RequestAppScreen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Orientation {
    /// Landscape orientation.
    Horizontal = 0,
    /// Portrait orientation.
    Vertical = 1,
}

/// Action type in `duo.screen.RequestAppScreen`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum RequestType {
    /// Open the requested screen.
    Open = 0,
    /// Resize an existing screen.
    Resize = 1,
}

/// `duo.screen.RequestAppScreen` (wire message type [`MSG_REQUEST_APP_SCREEN`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestAppScreen {
    /// Requested window type (0 = `PHONE_FULL_SCREEN`).
    pub window_type: WindowType,
    /// Orientation (1 = `VERTICAL`, 0 = `HORIZONTAL`).
    pub orientation: Orientation,
    /// Open or resize request.
    pub request_type: RequestType,
    /// Optional Android package name (empty for main screen mirror).
    pub package_name: String,
    /// Desired viewport width in pixels.
    pub screen_width: u32,
    /// Desired viewport height in pixels.
    pub screen_height: u32,
    /// Client-assigned screen id (`0` for main screen).
    pub screen_id: u32,
    /// Display density hint.
    pub screen_density: u32,
    /// `CreateScreenReason` value (`0` = `NONE`).
    pub screen_from: u32,
    /// Activity launch mode (`0` default).
    pub activity_mode: u32,
    /// Pad density hint (`0` default).
    pub screen_density_pad: u32,
}

impl RequestAppScreen {
    /// Default request to mirror the phone's main screen.
    #[must_use]
    pub fn main_screen(width: u32, height: u32) -> Self {
        Self {
            window_type: WindowType::PhoneFullScreen,
            orientation: Orientation::Vertical,
            request_type: RequestType::Open,
            package_name: String::new(),
            screen_width: width,
            screen_height: height,
            screen_id: 0,
            screen_density: 320,
            screen_from: 0,
            activity_mode: 0,
            screen_density_pad: 0,
        }
    }

    /// Open a parallel app display or resize the phone-assigned display using phone-default density.
    #[must_use]
    pub fn application(package: &str, screen: Option<u32>, width: u32, height: u32) -> Self {
        Self::application_with_density(package, screen, width, height, 0)
    }

    /// Open a parallel app display or resize the phone-assigned display with an explicit density hint.
    ///
    /// Sets both `screen_density` (field 8) and `screen_density_pad` (field 11) so phone and pad
    /// code paths on `HyperOS` receive the same density (`0` keeps the phone's native density).
    #[must_use]
    pub fn application_with_density(
        package: &str,
        screen: Option<u32>,
        width: u32,
        height: u32,
        density: u32,
    ) -> Self {
        Self {
            window_type: if width > height {
                WindowType::ParallelScreen
            } else {
                WindowType::PhoneFullScreen
            },
            orientation: if width >= height {
                Orientation::Horizontal
            } else {
                Orientation::Vertical
            },
            request_type: if screen.is_some() {
                RequestType::Resize
            } else {
                RequestType::Open
            },
            package_name: package.to_owned(),
            screen_id: screen.unwrap_or_default(),
            screen_from: if screen.is_some() { 0 } else { 19 },
            screen_density: density,
            screen_density_pad: density,
            ..Self::main_screen(width, height)
        }
    }

    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        enc.varint(1, u64::from(self.window_type as u32))
            .varint(2, u64::from(self.orientation as u32))
            .varint(3, u64::from(self.request_type as u32))
            .opt_text(4, Some(&self.package_name))
            .varint(5, u64::from(self.screen_width))
            .varint(6, u64::from(self.screen_height))
            .varint(7, u64::from(self.screen_id))
            .varint(8, u64::from(self.screen_density))
            .varint(9, u64::from(self.screen_from))
            .varint(10, u64::from(self.activity_mode))
            .varint(11, u64::from(self.screen_density_pad));
        enc.into_vec()
    }
}

/// Actions carried by `duo.screen.ProtoScreenAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ScreenActionKind {
    /// Close one virtual screen.
    CloseScreen = 0,
    /// Switch current task to a new screen.
    SwitchTaskToNewScreen = 1,
    /// Resize virtual screen.
    Resize = 2,
    /// Open an outbound app.
    OpenOutboundApp = 3,
    /// Open main mirror screen (`OPEN_MIRROR_SCREEN`).
    OpenMirrorScreen = 4,
    /// Destroy virtual screen (`DESTROY_SCREEN`).
    DestroyScreen = 5,
    /// Request screen configuration/info sync.
    SyncScreenInfo = 6,
    /// Acknowledge phone's `PREPARE_CHECK` (`PREPARE_RESULT`).
    PrepareResult = 12,
}

/// `duo.screen.ProtoScreenAction` (wire message type [`MSG_SCREEN_ACTION`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProtoScreenAction {
    /// Session identifier (`session_id`).
    pub session_id: u64,
    /// Target screen identifier (`screen_id`).
    pub screen_id: u32,
    /// Action enum value.
    pub action: u32,
    /// Viewport width.
    pub width: u32,
    /// Viewport height.
    pub height: u32,
    /// Optional app id.
    pub app_id: String,
    /// `CreateScreenReason` (`open_mirror_screen_from`).
    pub open_mirror_screen_from: u32,
    /// Density hint.
    pub density: u32,
    /// `prepare_result` (`1` = ready).
    pub prepare_result: u32,
    /// Whether display resolution adjustment is supported.
    pub is_support_display_adjust: bool,
}

impl ProtoScreenAction {
    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        if self.session_id != 0 {
            enc.varint(1, self.session_id);
        }
        enc.varint(2, u64::from(self.screen_id))
            .varint(3, u64::from(self.action));
        if self.width != 0 {
            enc.varint(4, u64::from(self.width));
        }
        if self.height != 0 {
            enc.varint(5, u64::from(self.height));
        }
        enc.opt_text(6, Some(&self.app_id));
        if self.open_mirror_screen_from != 0 {
            enc.varint(7, u64::from(self.open_mirror_screen_from));
        }
        if self.density != 0 {
            enc.varint(8, u64::from(self.density));
        }
        if self.prepare_result != 0 {
            enc.varint(12, u64::from(self.prepare_result));
        }
        if self.is_support_display_adjust {
            enc.varint(15, 1);
        }
        enc.into_vec()
    }

    /// Decodes from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = decode_pb_lenient(bytes)?;
        Ok(Self {
            session_id: pb::varint(&fields, 1).unwrap_or(0),
            screen_id: varint_u32(&fields, 2).unwrap_or(0),
            action: varint_u32(&fields, 3).unwrap_or(0),
            width: varint_u32(&fields, 4).unwrap_or(0),
            height: varint_u32(&fields, 5).unwrap_or(0),
            app_id: pb::text(&fields, 6).unwrap_or_default(),
            open_mirror_screen_from: varint_u32(&fields, 7).unwrap_or(0),
            density: varint_u32(&fields, 8).unwrap_or(0),
            prepare_result: varint_u32(&fields, 12).unwrap_or(0),
            is_support_display_adjust: pb::boolean(&fields, 15).unwrap_or(false),
        })
    }
}

/// Configuration event kind in `duo.screen.ProtoScreenConfigurationChanged`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ScreenConfiguration {
    /// New mirror screen created (`ON_CREATE`, carries initial `port`, `width`, `height`).
    OnCreate = 0,
    /// Video dimensions or orientation changed (`SIZE_CHANGED`).
    SizeChanged = 1,
    /// Task switch supported.
    SupportSwitchTaskToNewScreen = 2,
    /// Screen hidden (`ON_HIDE`).
    OnHide = 3,
    /// Full-screen mode toggled (`FULL_SCREEN_CHANGED`).
    FullScreenChanged = 4,
    /// Back press warning (`BACK_PRESS_WARNING`).
    BackPressWarning = 5,
    /// Focus updated (`ON_FOCUS`).
    OnFocus = 6,
    /// Pre-flight check before starting mirror stream (`PREPARE_CHECK`).
    PrepareCheck = 12,
}

/// `duo.screen.ProtoScreenConfigurationChanged` (wire message type [`MSG_SCREEN_CONFIG_CHANGED`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct ProtoScreenConfigurationChanged {
    /// Session ID assigned by the phone.
    pub session_id: u64,
    /// Virtual screen ID.
    pub screen_id: u32,
    /// Configuration event enum value (see [`ScreenConfiguration`]).
    pub configuration: u32,
    /// Whether acknowledgement is requested.
    pub ack: bool,
    /// Phone's `MiPlay` WFD RTSP TCP port (non-zero when stream server is ready).
    pub port: u32,
    /// Video frame width in pixels.
    pub width: u32,
    /// Video frame height in pixels.
    pub height: u32,
    /// Whether feature is supported.
    pub support: bool,
    /// Fullscreen indicator.
    pub full_screen: bool,
    /// App package ID if an app subscreen.
    pub app_id: String,
    /// Whether screen is currently landscape.
    pub is_landscape: bool,
    /// Human-readable app name.
    pub app_name: String,
}

impl ProtoScreenConfigurationChanged {
    /// Decodes from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = decode_pb_lenient(bytes)?;
        Ok(Self {
            session_id: pb::varint(&fields, 1).unwrap_or(0),
            screen_id: varint_u32(&fields, 2).unwrap_or(0),
            configuration: varint_u32(&fields, 3).unwrap_or(0),
            ack: pb::boolean(&fields, 4).unwrap_or(false),
            port: varint_u32(&fields, 5).unwrap_or(0),
            width: varint_u32(&fields, 6).unwrap_or(0),
            height: varint_u32(&fields, 7).unwrap_or(0),
            support: pb::boolean(&fields, 8).unwrap_or(false),
            full_screen: pb::boolean(&fields, 9).unwrap_or(false),
            app_id: pb::text(&fields, 11).unwrap_or_default(),
            is_landscape: pb::boolean(&fields, 14).unwrap_or(false),
            app_name: pb::text(&fields, 15).unwrap_or_default(),
        })
    }

    /// Encodes acknowledgement or configuration update to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        enc.varint(1, self.session_id)
            .varint(2, u64::from(self.screen_id))
            .varint(3, u64::from(self.configuration));
        if self.ack {
            enc.varint(4, 1);
        }
        if self.port != 0 {
            enc.varint(5, u64::from(self.port));
        }
        if self.width != 0 {
            enc.varint(6, u64::from(self.width));
        }
        if self.height != 0 {
            enc.varint(7, u64::from(self.height));
        }
        enc.into_vec()
    }
}

/// Mouse action enum in `duo.screen.ProtoMouse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum MouseAction {
    /// Primary button pressed.
    LeftDown = 0,
    /// Primary button released.
    LeftUp = 1,
    /// Secondary button pressed.
    RightDown = 2,
    /// Secondary button released.
    RightUp = 3,
    /// Primary double click.
    LeftDoubleClick = 4,
    /// Cursor moved.
    Move = 5,
    /// Scroll wheel up/forward.
    WheelForward = 6,
    /// Scroll wheel down/backward.
    WheelBackward = 7,
    /// Scroll wheel left.
    WheelLeft = 8,
    /// Scroll wheel right.
    WheelRight = 9,
}

/// `duo.screen.ProtoMouse` (wire message type [`MSG_MOUSE`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtoMouse {
    /// Session ID.
    pub session_id: u64,
    /// Target screen ID.
    pub screen_id: u32,
    /// Mouse action.
    pub action: MouseAction,
    /// Modifier/button state bitmask.
    pub state: u32,
    /// X coordinate in target screen pixels.
    pub x: i32,
    /// Y coordinate in target screen pixels.
    pub y: i32,
    /// Local scroll delta. Wheel actions encode its magnitude on the wire.
    pub scroll_delta: i32,
    /// Event timestamp in milliseconds.
    pub event_time: u64,
}

impl ProtoMouse {
    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        enc.varint(1, self.session_id)
            .varint(2, u64::from(self.screen_id))
            .varint(3, u64::from(self.action as u32))
            .varint(4, u64::from(self.state));
        encode_i32(&mut enc, 5, self.x);
        encode_i32(&mut enc, 6, self.y);
        let scroll_delta = match self.action {
            // The wheel action already carries the direction.
            MouseAction::WheelForward
            | MouseAction::WheelBackward
            | MouseAction::WheelLeft
            | MouseAction::WheelRight => self.scroll_delta.saturating_abs(),
            _ => self.scroll_delta,
        };
        if scroll_delta != 0 {
            encode_i32(&mut enc, 7, scroll_delta);
        }
        if self.event_time != 0 {
            enc.varint(8, self.event_time);
        }
        enc.into_vec()
    }
}

/// Touch action constants matching Android `MotionEvent` actions (`ACTION_DOWN = 0`, `UP = 1`, `MOVE = 2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum TouchAction {
    /// Touch down.
    Down = 0,
    /// Touch up.
    Up = 1,
    /// Touch drag / move.
    Move = 2,
    /// Touch cancel.
    Cancel = 3,
}

/// Single pointer coordinate in `duo.screen.ProtoFinger`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct FingerCoord {
    /// X coordinate in target screen pixels.
    pub x: i32,
    /// Y coordinate in target screen pixels.
    pub y: i32,
    /// Pointer identifier (`0` for primary touch).
    pub pointer_id: i32,
}

/// `duo.screen.ProtoFinger` (wire message type [`MSG_FINGER`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtoFinger {
    /// Session ID.
    pub session_id: u64,
    /// Target screen ID.
    pub screen_id: u32,
    /// Android touch action, including the pointer index for pointer-down/up.
    pub action: u32,
    /// Pointer coordinates.
    pub coords: Vec<FingerCoord>,
    /// X precision (usually `1`).
    pub x_precision: i32,
    /// Y precision (usually `1`).
    pub y_precision: i32,
    /// Active pointer count.
    pub pointer_count: i32,
}

impl ProtoFinger {
    /// Maximum number of Android touch pointers in one event.
    pub const MAX_POINTERS: usize = 32;

    /// Convenience constructor for a single-finger touch event.
    #[must_use]
    pub fn single(session_id: u64, screen_id: u32, action: TouchAction, x: i32, y: i32) -> Self {
        Self {
            session_id,
            screen_id,
            action: action as u32,
            coords: vec![FingerCoord {
                x,
                y,
                pointer_id: 0,
            }],
            x_precision: 1,
            y_precision: 1,
            pointer_count: 1,
        }
    }

    /// Creates a touch frame from the complete, ordered pointer list.
    #[must_use]
    pub fn from_pointers(action: u32, coords: &[FingerCoord]) -> Option<Self> {
        match (action & 0xff, action >> 8) {
            (0 | 1, 0) if coords.len() == 1 => {}
            (2 | 3, 0) if (1..=Self::MAX_POINTERS).contains(&coords.len()) => {}
            (5 | 6, index)
                if (2..=Self::MAX_POINTERS).contains(&coords.len())
                    && (index as usize) < coords.len() => {}
            _ => return None,
        }
        let mut seen = 0_u32;
        for coord in coords {
            let bit = 1_u32.checked_shl(u32::try_from(coord.pointer_id).ok()?)?;
            if seen & bit != 0 {
                return None;
            }
            seen |= bit;
        }
        Some(Self {
            session_id: 0,
            screen_id: 0,
            action,
            coords: coords.to_vec(),
            x_precision: 1,
            y_precision: 1,
            pointer_count: i32::try_from(coords.len()).ok()?,
        })
    }

    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        enc.varint(1, self.session_id)
            .varint(2, u64::from(self.screen_id))
            .varint(3, u64::from(self.action));
        for coord in &self.coords {
            let mut c = Encoder::new();
            encode_i32(&mut c, 1, coord.x);
            encode_i32(&mut c, 2, coord.y);
            encode_i32(&mut c, 3, coord.pointer_id);
            enc.bytes(4, c.as_slice());
        }
        encode_i32(&mut enc, 5, self.x_precision);
        encode_i32(&mut enc, 6, self.y_precision);
        encode_i32(&mut enc, 7, self.pointer_count);
        enc.into_vec()
    }
}

/// Key event payload inside `duo.screen.ProtoKeyboard`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtoKeyEvent {
    /// Android or HID keycode.
    pub code: i32,
    /// Modifier state bitmask (`meta_info`).
    pub meta_info: i32,
    /// Whether key is pressed (`true`) or released (`false`).
    pub down: bool,
}

/// `duo.screen.ProtoKeyboard` (wire message type [`MSG_KEYBOARD`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtoKeyboard {
    /// Session ID.
    pub session_id: u64,
    /// Screen ID.
    pub screen_id: u32,
    /// Optional structured key event.
    pub key_event: Option<ProtoKeyEvent>,
    /// Optional UTF-8 text commit.
    pub text: String,
    /// Whether `key_event.code` is an Android `KeyEvent.KEYCODE_*`.
    pub is_android_key: bool,
}

impl ProtoKeyboard {
    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        enc.varint(1, self.session_id)
            .varint(2, u64::from(self.screen_id));
        if let Some(ev) = self.key_event {
            let mut inner = Encoder::new();
            encode_i32(&mut inner, 1, ev.code);
            encode_i32(&mut inner, 2, ev.meta_info);
            inner.varint(3, u64::from(ev.down));
            enc.bytes(3, inner.as_slice());
        } else if !self.text.is_empty() {
            // `inputType` is a protobuf oneof. Writing an empty field-4 text
            // after a field-3 key event selects the empty text arm on the
            // phone and can make HyperOS open the software IME.
            enc.opt_text(4, Some(&self.text));
        }
        if self.key_event.is_some() && self.is_android_key {
            enc.varint(5, 1);
        }
        enc.into_vec()
    }
}

/// System navigation commands in `duo.screen.ProtoCommand`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum CommandType {
    /// Android Home key (`HOME = 0`).
    Home = 0,
    /// Android Back key (`BACK = 1`).
    Back = 1,
    /// Android Overview / Recents key (`MENU = 2`).
    Menu = 2,
}

/// `duo.screen.ProtoCommand` (wire message type [`MSG_COMMAND`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtoCommand {
    /// Target screen ID.
    pub screen_id: u32,
    /// Key press (`true`) or release (`false`).
    pub down: bool,
    /// Navigation command type.
    pub command_type: CommandType,
}

impl ProtoCommand {
    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        enc.varint(1, u64::from(self.screen_id))
            .varint(2, u64::from(self.down))
            .varint(3, u64::from(self.command_type as u32));
        enc.into_vec()
    }
}

/// `duo.screen.ProtoScreenPermission` (wire message type [`MSG_SCREEN_PERMISSION`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProtoScreenPermission {
    /// Session ID assigned by the phone.
    pub session_id: u64,
    /// Requesting device ID.
    pub device_id: String,
    /// Permission state reported by phone (`3` = requesting confirmation, `1` = granted, `2` = denied).
    pub permission_state: u32,
}

impl ProtoScreenPermission {
    /// Decodes from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = decode_pb_lenient(bytes)?;
        Ok(Self {
            session_id: pb::varint(&fields, 1).unwrap_or(0),
            device_id: pb::text(&fields, 2).unwrap_or_default(),
            permission_state: varint_u32(&fields, 3).unwrap_or(0),
        })
    }
}

/// `duo.screen.ProtoSimpleEvent` (wire message type [`MSG_SIMPLE_EVENT`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProtoSimpleEvent {
    /// Session ID.
    pub session_id: u64,
    /// Event enum number.
    pub event: u32,
    /// Optional string payload.
    pub v_str: String,
    /// Optional uint32 value.
    pub v_uint32: u32,
    /// Optional uint64 value.
    pub v_uint64: u64,
    /// Optional bool value.
    pub v_bool: bool,
}

impl ProtoSimpleEvent {
    /// Decodes from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = decode_pb_lenient(bytes)?;
        Ok(Self {
            session_id: pb::varint(&fields, 1).unwrap_or(0),
            event: varint_u32(&fields, 2).unwrap_or(0),
            v_str: pb::text(&fields, 3).unwrap_or_default(),
            v_uint32: varint_u32(&fields, 4).unwrap_or(0),
            v_uint64: pb::varint(&fields, 5).unwrap_or(0),
            v_bool: pb::boolean(&fields, 6).unwrap_or(false),
        })
    }

    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        enc.varint(1, self.session_id)
            .varint(2, u64::from(self.event))
            .opt_text(3, Some(&self.v_str));
        if self.v_uint32 != 0 {
            enc.varint(4, u64::from(self.v_uint32));
        }
        if self.v_uint64 != 0 {
            enc.varint(5, self.v_uint64);
        }
        if self.v_bool {
            enc.varint(6, 1);
        }
        enc.into_vec()
    }
}

/// Property types carried by `duo.screen.ProtoValueChanged` (wire message [`MSG_VALUE_CHANGED`]).
pub mod value_changed_type {
    /// Display power lock state (`SCREEN_LOCK = 2`).
    pub const SCREEN_LOCK: u32 = 2;
    /// Sensitive/secure UI window active (`SECURITY_WINDOWS = 4`).
    pub const SECURITY_WINDOWS: u32 = 4;
    /// Android keyguard lockscreen state (`KEYGUARD_LOCK = 6`).
    pub const KEYGUARD_LOCK: u32 = 6;
    /// Request phone wake-up (`REQUEST_WAKE_UP = 9`).
    pub const REQUEST_WAKE_UP: u32 = 9;
    /// Request remote device lock (`REQUEST_LOCK = 15`).
    pub const REQUEST_LOCK: u32 = 15;
    /// External input device connected to this display.
    pub const HAS_INPUT_DEVICE: u32 = 17;
}

/// `duo.screen.ProtoValueChanged` (wire message type [`MSG_VALUE_CHANGED`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProtoValueChanged {
    /// Changed property enum (see [`value_changed_type`]).
    pub value_type: u32,
    /// Virtual screen ID.
    pub screen_id: u32,
    /// Optional string value.
    pub v_str: String,
    /// Optional uint32 value.
    pub v_uint32: u32,
    /// Optional uint64 value.
    pub v_uint64: u64,
    /// Optional bool value (e.g. `true` = keyguard locked).
    pub v_bool: bool,
    /// Invisible mode flag.
    pub is_invisible_mode: bool,
}

impl ProtoValueChanged {
    /// Advertise a hardware keyboard for this display only.
    #[must_use]
    pub fn input_device(screen_id: u32, connected: bool) -> Vec<u8> {
        let mut enc = Encoder::new();
        enc.varint(1, u64::from(value_changed_type::HAS_INPUT_DEVICE))
            .varint(2, u64::from(screen_id))
            .varint(6, u64::from(connected));
        enc.into_vec()
    }

    /// Decodes from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = decode_pb_lenient(bytes)?;
        Ok(Self {
            value_type: varint_u32(&fields, 1).unwrap_or(0),
            screen_id: varint_u32(&fields, 2).unwrap_or(0),
            v_str: pb::text(&fields, 3).unwrap_or_default(),
            v_uint32: varint_u32(&fields, 4).unwrap_or(0),
            v_uint64: pb::varint(&fields, 5).unwrap_or(0),
            v_bool: pb::boolean(&fields, 6).unwrap_or(false),
            is_invisible_mode: pb::boolean(&fields, 7).unwrap_or(false),
        })
    }
}

/// Top-level message kinds in `duo.screen.Duo_Screen_Trust` (wire message [`MSG_TRUST`]).
pub mod trust_msg_type {
    /// Client status query (`status_action = 0`).
    pub const STATUS_ACTION: u32 = 0;
    /// Phone status report (`status_event = 1`).
    pub const STATUS_EVENT: u32 = 1;
    /// Client bind/unbind trigger (`bind_action = 2`).
    pub const BIND_ACTION: u32 = 2;
    /// Phone bind result (`bind_event = 3`).
    pub const BIND_EVENT: u32 = 3;
    /// Client unlock/auth request (`auth_action = 4`).
    pub const AUTH_ACTION: u32 = 4;
    /// Phone auth/unlock result (`auth_event = 5`).
    pub const AUTH_EVENT: u32 = 5;
}

/// Client capability query inside [`DuoScreenTrust::status_action`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrustStatusAction {
    /// Requested auth features (`[1]` = keyguard unlock).
    pub auth_features: Vec<u32>,
    /// Supported auth method enums (`[4, 5]` = Touch ID / biometrics).
    pub auth_methods: Vec<u32>,
}

/// Phone authentication status reported inside [`TrustStatusEvent::auth`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrustAuthStatus {
    /// Supported feature list (`[1]`).
    pub features: Vec<u32>,
    /// Protocol support version (`2`).
    pub support_version: u32,
    /// Compatibility level (`0` default).
    pub compatibility: u32,
    /// Feature enable status on phone (`1` = enabled).
    pub enable_status: u32,
    /// Bind status on phone (`0` = bound, `1` = not bound).
    pub bind_status: u32,
    /// Local device risk score (`0` = normal).
    pub local_risk: u32,
    /// Remote device risk score (`0` = normal).
    pub remote_risk: u32,
}

/// Phone status response inside [`DuoScreenTrust::status_event`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrustStatusEvent {
    /// Status code (`0` = ok).
    pub code: u32,
    /// Phone keyguard lock status.
    pub local_keyguard_status: u32,
    /// Remote keyguard lock status.
    pub remote_keyguard_status: u32,
    /// Biometric trust capability & bind state.
    pub auth: Option<TrustAuthStatus>,
}

/// Client bind trigger inside [`DuoScreenTrust::bind_action`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct TrustBindAction {
    /// Whether to unbind rather than bind.
    pub unbind: bool,
    /// Whether to cancel an in-flight bind.
    pub cancel: bool,
    /// Feature identifier (`1` = unlock).
    pub feature: u32,
    /// Whether to raise unlock/bind confirmation UI on phone (`true`).
    pub unlock_ui: bool,
    /// Whether to ignore prior enable status (`false`).
    pub ignore_auth_enable_status: bool,
}

/// Phone bind outcome inside [`DuoScreenTrust::bind_event`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrustBindEvent {
    /// Whether event corresponds to an unbind action.
    pub unbind: bool,
    /// Result code (`0` = success).
    pub code: u32,
    /// Feature identifier (`1`).
    pub feature: u32,
}

/// Client unlock trigger inside [`DuoScreenTrust::auth_action`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrustAuthAction {
    /// Feature identifier (`1` = unlock).
    pub feature: u32,
    /// Cancel in-flight authentication.
    pub cancel: bool,
    /// Biometric method (`5` = Touch ID / local biometry).
    pub method: u32,
    /// Whether user explicitly tapped unlock UI (`unlock_ui`).
    pub unlock_ui: bool,
    /// Ignore auth enable status check (`true` when forcing prompt).
    pub ignore_auth_enable_status: bool,
}

/// Phone unlock outcome inside [`DuoScreenTrust::auth_event`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TrustAuthEvent {
    /// Feature identifier (`1`).
    pub feature: u32,
    /// Result code (`0` = unlocked, `2` = cancelled/failed).
    pub code: u32,
}

/// `LiveScreen.Duo_Screen_Trust` (wire message type [`MSG_TRUST`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DuoScreenTrust {
    /// Event/action discriminator (see [`trust_msg_type`]).
    pub msg_type: u32,
    /// Per-request session identifier.
    pub session_id: u64,
    /// Query status action (`msg_type == 0`).
    pub status_action: Option<TrustStatusAction>,
    /// Reported phone status event (`msg_type == 1`).
    pub status_event: Option<TrustStatusEvent>,
    /// Bind action (`msg_type == 2`).
    pub bind_action: Option<TrustBindAction>,
    /// Bind event (`msg_type == 3`).
    pub bind_event: Option<TrustBindEvent>,
    /// Auth/unlock action (`msg_type == 4`).
    pub auth_action: Option<TrustAuthAction>,
    /// Auth/unlock event (`msg_type == 5`).
    pub auth_event: Option<TrustAuthEvent>,
}

impl DuoScreenTrust {
    /// Constructs a `status_action` query matching `LiveScreenTrustManager`.
    #[must_use]
    pub fn status_query(session_id: u64) -> Self {
        Self {
            msg_type: trust_msg_type::STATUS_ACTION,
            session_id,
            status_action: Some(TrustStatusAction {
                auth_features: vec![1],
                auth_methods: vec![4, 5],
            }),
            ..Self::default()
        }
    }

    /// Constructs a `bind_action` message prompting one-time binding on the phone.
    #[must_use]
    pub fn bind_request(session_id: u64, unlock_ui: bool) -> Self {
        Self {
            msg_type: trust_msg_type::BIND_ACTION,
            session_id,
            bind_action: Some(TrustBindAction {
                unbind: false,
                cancel: false,
                feature: 1,
                unlock_ui,
                ignore_auth_enable_status: false,
            }),
            ..Self::default()
        }
    }

    /// Constructs an `auth_action` message triggering biometric unlock via `MiTrustService`.
    #[must_use]
    pub fn auth_request(session_id: u64, unlock_ui: bool) -> Self {
        Self {
            msg_type: trust_msg_type::AUTH_ACTION,
            session_id,
            auth_action: Some(TrustAuthAction {
                feature: 1,
                cancel: false,
                method: 5,
                unlock_ui,
                ignore_auth_enable_status: true,
            }),
            ..Self::default()
        }
    }

    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        if self.msg_type != 0 {
            enc.varint(1, u64::from(self.msg_type));
        }
        if self.session_id != 0 {
            enc.varint(2, self.session_id);
        }
        if let Some(status) = &self.status_action {
            let mut inner = Encoder::new();
            for &feat in &status.auth_features {
                inner.varint(1, u64::from(feat));
            }
            for &method in &status.auth_methods {
                inner.varint(4, u64::from(method));
            }
            enc.bytes(3, inner.as_slice());
        }
        if let Some(bind) = &self.bind_action {
            let mut inner = Encoder::new();
            if bind.unbind {
                inner.varint(1, 1);
            }
            if bind.cancel {
                inner.varint(2, 1);
            }
            if bind.feature != 0 {
                inner.varint(3, u64::from(bind.feature));
            }
            if bind.unlock_ui {
                inner.varint(5, 1);
            }
            if bind.ignore_auth_enable_status {
                inner.varint(6, 1);
            }
            enc.bytes(5, inner.as_slice());
        }
        if let Some(auth) = &self.auth_action {
            let mut inner = Encoder::new();
            if auth.feature != 0 {
                inner.varint(1, u64::from(auth.feature));
            }
            if auth.cancel {
                inner.varint(2, 1);
            }
            if auth.method != 0 {
                inner.varint(3, u64::from(auth.method));
            }
            if auth.unlock_ui {
                inner.varint(5, 1);
            }
            if auth.ignore_auth_enable_status {
                inner.varint(7, 1);
            }
            enc.bytes(7, inner.as_slice());
        }
        enc.into_vec()
    }

    /// Decodes from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = decode_pb_lenient(bytes)?;
        let status_event = pb::bytes(&fields, 4)
            .map(decode_trust_status_event)
            .transpose()?;
        let bind_event = pb::bytes(&fields, 6)
            .map(decode_trust_bind_event)
            .transpose()?;
        let auth_event = pb::bytes(&fields, 8)
            .map(decode_trust_auth_event)
            .transpose()?;
        Ok(Self {
            msg_type: varint_u32(&fields, 1).unwrap_or(0),
            session_id: pb::varint(&fields, 2).unwrap_or(0),
            status_action: None,
            status_event,
            bind_action: None,
            bind_event,
            auth_action: None,
            auth_event,
        })
    }
}

fn decode_trust_status_event(bytes: &[u8]) -> Result<TrustStatusEvent, PbError> {
    let fields = decode_pb_lenient(bytes)?;
    let auth = pb::bytes(&fields, 4)
        .map(|raw| {
            let f = decode_pb_lenient(raw)?;
            let mut features = Vec::new();
            for item in &f {
                if item.number == 1 {
                    match &item.value {
                        Field::Varint(v) => {
                            if let Ok(u) = u32::try_from(*v) {
                                features.push(u);
                            }
                        }
                        Field::Bytes(packed) => {
                            let mut off = 0;
                            while off < packed.len() {
                                let (v, used) = decode_varint(&packed[off..])?;
                                off += used;
                                if let Ok(u) = u32::try_from(v) {
                                    features.push(u);
                                }
                            }
                        }
                        Field::Text(_) => {}
                    }
                }
            }
            Ok::<TrustAuthStatus, PbError>(TrustAuthStatus {
                features,
                support_version: varint_u32(&f, 2).unwrap_or(0),
                compatibility: varint_u32(&f, 3).unwrap_or(0),
                enable_status: varint_u32(&f, 4).unwrap_or(0),
                bind_status: varint_u32(&f, 5).unwrap_or(0),
                local_risk: varint_u32(&f, 6).unwrap_or(0),
                remote_risk: varint_u32(&f, 7).unwrap_or(0),
            })
        })
        .transpose()?;
    Ok(TrustStatusEvent {
        code: varint_u32(&fields, 1).unwrap_or(0),
        local_keyguard_status: varint_u32(&fields, 2).unwrap_or(0),
        remote_keyguard_status: varint_u32(&fields, 3).unwrap_or(0),
        auth,
    })
}

fn decode_trust_bind_event(bytes: &[u8]) -> Result<TrustBindEvent, PbError> {
    let fields = decode_pb_lenient(bytes)?;
    Ok(TrustBindEvent {
        unbind: pb::boolean(&fields, 1).unwrap_or(false),
        code: varint_u32(&fields, 2).unwrap_or(0),
        feature: varint_u32(&fields, 3).unwrap_or(0),
    })
}

fn decode_trust_auth_event(bytes: &[u8]) -> Result<TrustAuthEvent, PbError> {
    let fields = decode_pb_lenient(bytes)?;
    Ok(TrustAuthEvent {
        feature: varint_u32(&fields, 1).unwrap_or(0),
        code: varint_u32(&fields, 2).unwrap_or(0),
    })
}

/// Action kind carried by `duo.screen.ProtoDrag` (wire message [`MSG_DRAG`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum DragAction {
    /// Start a drag session (`START = 0`).
    #[default]
    Start = 0,
    /// Pointer entered the mirror viewport (`ENTER = 1`).
    Enter = 1,
    /// Pointer left the mirror viewport (`LEAVE = 2`).
    Leave = 2,
    /// Pointer moved within the mirror viewport (`MOVE = 3`).
    Move = 3,
    /// Payload dropped at `(x, y)` (`DROP = 4`).
    Drop = 4,
    /// Drag cancelled (`CANCEL = 5`).
    Cancel = 5,
    /// Drag completed cleanly (`FINISH = 6`).
    Finish = 6,
    /// Drag preview shadow bitmap update (`SHADOW = 7`).
    Shadow = 7,
    /// Drop-target acceptability update (`ACCEPTABLE = 8`).
    Acceptable = 8,
    /// Clean up stale drag state (`CLEAN = 9`).
    Clean = 9,
}

impl DragAction {
    /// Converts a wire enum number into [`DragAction`].
    #[must_use]
    pub const fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Start),
            1 => Some(Self::Enter),
            2 => Some(Self::Leave),
            3 => Some(Self::Move),
            4 => Some(Self::Drop),
            5 => Some(Self::Cancel),
            6 => Some(Self::Finish),
            7 => Some(Self::Shadow),
            8 => Some(Self::Acceptable),
            9 => Some(Self::Clean),
            _ => None,
        }
    }
}

/// Payload format carried by `duo.screen.ProtoClipData.Data`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum ClipDataFormat {
    /// Plain UTF-8 text (`TEXT = 0`).
    #[default]
    Text = 0,
    /// Encoded bitmap/image bytes (`BITMAP = 1`).
    Bitmap = 1,
    /// Rich text format (`RTF = 2`).
    Rtf = 2,
}

impl ClipDataFormat {
    /// Converts a wire enum number into [`ClipDataFormat`].
    #[must_use]
    pub const fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Text),
            1 => Some(Self::Bitmap),
            2 => Some(Self::Rtf),
            _ => None,
        }
    }
}

/// One file descriptor inside `duo.screen.ProtoClipData` (`field 2`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProtoClipDataFile {
    /// File URL (`file:///...` or remote URI, field 1).
    pub url: String,
    /// File basename (`lastPathComponent`, field 2).
    pub name: String,
    /// File size in bytes (field 3).
    pub size: u64,
    /// Optional thumbnail/icon bytes (field 4).
    pub icon: Vec<u8>,
}

impl ProtoClipDataFile {
    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        if !self.url.is_empty() {
            enc.text(1, &self.url);
        }
        if !self.name.is_empty() {
            enc.text(2, &self.name);
        }
        if self.size != 0 {
            enc.varint(3, self.size);
        }
        if !self.icon.is_empty() {
            enc.bytes(4, &self.icon);
        }
        enc.into_vec()
    }

    /// Decodes from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = decode_pb_lenient(bytes)?;
        Ok(Self {
            url: pb::text(&fields, 1).unwrap_or_default(),
            name: pb::text(&fields, 2).unwrap_or_default(),
            size: pb::varint(&fields, 3).unwrap_or(0),
            icon: pb::bytes(&fields, 4).unwrap_or_default().to_vec(),
        })
    }
}

/// One inline data item inside `duo.screen.ProtoClipData` (`field 3`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProtoClipDataItem {
    /// Content format (field 1).
    pub format: ClipDataFormat,
    /// Raw payload bytes (field 2).
    pub content: Vec<u8>,
    /// Optional source URL (field 3).
    pub url: String,
    /// Declared content size in bytes (field 4).
    pub size: u32,
    /// Optional text subtype/MIME hint (field 5).
    pub text_type: String,
}

impl ProtoClipDataItem {
    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        if self.format as u32 != 0 {
            enc.varint(1, u64::from(self.format as u32));
        }
        if !self.content.is_empty() {
            enc.bytes(2, &self.content);
        }
        if !self.url.is_empty() {
            enc.text(3, &self.url);
        }
        if self.size != 0 {
            enc.varint(4, u64::from(self.size));
        }
        if !self.text_type.is_empty() {
            enc.text(5, &self.text_type);
        }
        enc.into_vec()
    }

    /// Decodes from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = decode_pb_lenient(bytes)?;
        let format = varint_u32(&fields, 1)
            .and_then(ClipDataFormat::from_u32)
            .unwrap_or_default();
        Ok(Self {
            format,
            content: pb::bytes(&fields, 2).unwrap_or_default().to_vec(),
            url: pb::text(&fields, 3).unwrap_or_default(),
            size: varint_u32(&fields, 4).unwrap_or(0),
            text_type: pb::text(&fields, 5).unwrap_or_default(),
        })
    }
}

/// `duo.screen.ProtoClipData` container carried by `ProtoDrag` and `ProtoClipboard`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProtoClipData {
    /// File list (`f`, field 2).
    pub files: Vec<ProtoClipDataFile>,
    /// Inline data items (`d`, field 3).
    pub items: Vec<ProtoClipDataItem>,
}

impl ProtoClipData {
    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        for file in &self.files {
            enc.bytes(2, &file.encode());
        }
        for item in &self.items {
            enc.bytes(3, &item.encode());
        }
        enc.into_vec()
    }

    /// Decodes from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = decode_pb_lenient(bytes)?;
        let mut files = Vec::new();
        let mut items = Vec::new();
        for field in &fields {
            if let Field::Bytes(raw) = &field.value {
                match field.number {
                    2 => files.push(ProtoClipDataFile::decode(raw)?),
                    3 => items.push(ProtoClipDataItem::decode(raw)?),
                    _ => {}
                }
            }
        }
        Ok(Self { files, items })
    }
}

/// `duo.screen.ProtoClipboard` (wire message type [`MSG_CLIPBOARD`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProtoClipboard {
    /// Mirror session ID.
    pub session_id: u64,
    /// Target virtual display ID.
    pub screen_id: u32,
    /// Clipboard payload shared with the phone.
    pub data: Option<ProtoClipData>,
}

impl ProtoClipboard {
    /// Builds a plain-text clipboard update for one mirrored display.
    #[must_use]
    pub fn from_text(session_id: u64, screen_id: u32, text: &str) -> Self {
        Self {
            session_id,
            screen_id,
            data: Some(ProtoClipData {
                files: Vec::new(),
                items: vec![ProtoClipDataItem {
                    format: ClipDataFormat::Text,
                    content: text.as_bytes().to_vec(),
                    url: String::new(),
                    size: u32::try_from(text.len()).unwrap_or(u32::MAX),
                    text_type: "text/plain".to_owned(),
                }],
            }),
        }
    }

    /// Returns the first valid UTF-8 text item in this clipboard update.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        self.data.as_ref()?.items.iter().find_map(|item| {
            (item.format == ClipDataFormat::Text && !item.content.is_empty())
                .then(|| std::str::from_utf8(&item.content).ok())
                .flatten()
        })
    }

    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        if self.session_id != 0 {
            enc.varint(1, self.session_id);
        }
        if self.screen_id != 0 {
            enc.varint(2, u64::from(self.screen_id));
        }
        if let Some(data) = &self.data {
            enc.bytes(3, &data.encode());
        }
        enc.into_vec()
    }

    /// Decodes from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = decode_pb_lenient(bytes)?;
        Ok(Self {
            session_id: pb::varint(&fields, 1).unwrap_or(0),
            screen_id: varint_u32(&fields, 2).unwrap_or(0),
            data: pb::bytes(&fields, 3)
                .map(ProtoClipData::decode)
                .transpose()?,
        })
    }
}

/// `duo.screen.ProtoDrag` (wire message type [`MSG_DRAG`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProtoDrag {
    /// Drag session identifier (field 1).
    pub session_id: u64,
    /// Drag lifecycle action (field 2).
    pub action: DragAction,
    /// Target virtual display ID (field 3).
    pub screen_id: u32,
    /// Phone display X pixel coordinate (field 4).
    pub x: i32,
    /// Phone display Y pixel coordinate (field 5).
    pub y: i32,
    /// Optional dragged files/text descriptor (field 6).
    pub data: Option<ProtoClipData>,
    /// Optional drag shadow PNG/bitmap bytes (field 7).
    pub shadow: Vec<u8>,
    /// Whether the remote target can accept the drop (field 8).
    pub acceptable: bool,
}

impl ProtoDrag {
    /// Serializes to protobuf bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut enc = Encoder::new();
        if self.session_id != 0 {
            enc.varint(1, self.session_id);
        }
        if self.action as u32 != 0 {
            enc.varint(2, u64::from(self.action as u32));
        }
        if self.screen_id != 0 {
            enc.varint(3, u64::from(self.screen_id));
        }
        if self.x != 0 {
            encode_i32(&mut enc, 4, self.x);
        }
        if self.y != 0 {
            encode_i32(&mut enc, 5, self.y);
        }
        if let Some(data) = &self.data {
            enc.bytes(6, &data.encode());
        }
        if !self.shadow.is_empty() {
            enc.bytes(7, &self.shadow);
        }
        if self.acceptable {
            enc.varint(8, 1);
        }
        enc.into_vec()
    }

    /// Decodes from protobuf bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, PbError> {
        let fields = decode_pb_lenient(bytes)?;
        let action = varint_u32(&fields, 2)
            .and_then(DragAction::from_u32)
            .unwrap_or(DragAction::Start);
        let data = pb::bytes(&fields, 6)
            .map(ProtoClipData::decode)
            .transpose()?;
        Ok(Self {
            session_id: pb::varint(&fields, 1).unwrap_or(0),
            action,
            screen_id: varint_u32(&fields, 3).unwrap_or(0),
            x: varint_i32(&fields, 4).unwrap_or(0),
            y: varint_i32(&fields, 5).unwrap_or(0),
            data,
            shadow: pb::bytes(&fields, 7).unwrap_or_default().to_vec(),
            acceptable: pb::boolean(&fields, 8).unwrap_or(false),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proto_drag_and_clip_data_round_trip() {
        let msg = ProtoDrag {
            session_id: 987_654,
            action: DragAction::Drop,
            screen_id: 2,
            x: 540,
            y: 1920,
            data: Some(ProtoClipData {
                files: vec![ProtoClipDataFile {
                    url: "file:///Users/demo/photo.png".to_owned(),
                    name: "photo.png".to_owned(),
                    size: 4096,
                    icon: vec![0x89, 0x50, 0x4E, 0x47],
                }],
                items: vec![ProtoClipDataItem {
                    format: ClipDataFormat::Text,
                    content: b"hello".to_vec(),
                    url: String::new(),
                    size: 5,
                    text_type: "text/plain".to_owned(),
                }],
            }),
            shadow: vec![1, 2, 3],
            acceptable: true,
        };
        let encoded = msg.encode();
        let decoded = ProtoDrag::decode(&encoded).expect("decode ProtoDrag");
        assert_eq!(decoded, msg);

        let start = ProtoDrag {
            session_id: 1,
            action: DragAction::Start,
            screen_id: 1,
            ..ProtoDrag::default()
        };
        let decoded_start = ProtoDrag::decode(&start.encode()).expect("decode start");
        assert_eq!(decoded_start, start);
    }

    #[test]
    fn proto_clipboard_round_trips_text_and_ignores_non_text_items() {
        let message = ProtoClipboard::from_text(0x1234_5678, 7, "电脑到手机");
        let decoded = ProtoClipboard::decode(&message.encode()).unwrap();
        assert_eq!(decoded.session_id, 0x1234_5678);
        assert_eq!(decoded.screen_id, 7);
        assert_eq!(decoded.text(), Some("电脑到手机"));

        let bitmap_only = ProtoClipboard {
            session_id: 1,
            screen_id: 0,
            data: Some(ProtoClipData {
                files: Vec::new(),
                items: vec![ProtoClipDataItem {
                    format: ClipDataFormat::Bitmap,
                    content: vec![1, 2, 3],
                    ..ProtoClipDataItem::default()
                }],
            }),
        };
        assert_eq!(
            ProtoClipboard::decode(&bitmap_only.encode())
                .unwrap()
                .text(),
            None
        );
    }

    #[test]
    fn proto_clipboard_decodes_phone_text_wire_shape() {
        // ProtoClipboard { sessionID=9, screenID=2, data=ProtoClipData {
        //   items=[DataMessage { content="hi", size=2, textType="text/plain" }] } }
        let item = [
            0x12, 0x02, b'h', b'i', 0x20, 0x02, 0x2a, 0x0a, b't', b'e', b'x', b't', b'/', b'p',
            b'l', b'a', b'i', b'n',
        ];
        let mut data = vec![0x1a, u8::try_from(item.len()).unwrap()];
        data.extend_from_slice(&item);
        let mut message = vec![0x08, 0x09, 0x10, 0x02, 0x1a];
        message.push(u8::try_from(data.len()).unwrap());
        message.extend_from_slice(&data);

        let decoded = ProtoClipboard::decode(&message).unwrap();
        assert_eq!(decoded.session_id, 9);
        assert_eq!(decoded.screen_id, 2);
        assert_eq!(decoded.text(), Some("hi"));
    }

    #[test]
    fn keyboard_key_event_does_not_emit_an_empty_text_oneof() {
        let message = ProtoKeyboard {
            session_id: 9,
            screen_id: 2,
            key_event: Some(ProtoKeyEvent {
                code: 29,
                meta_info: 0,
                down: true,
            }),
            text: String::new(),
            is_android_key: true,
        };
        let fields = decode_pb_lenient(&message.encode()).unwrap();
        assert!(pb::bytes(&fields, 3).is_some());
        assert!(pb::bytes(&fields, 4).is_none());
        assert_eq!(pb::boolean(&fields, 5), Some(true));

        let text = ProtoKeyboard {
            session_id: 9,
            screen_id: 2,
            key_event: None,
            text: "你好".to_owned(),
            is_android_key: false,
        };
        let fields = decode_pb_lenient(&text.encode()).unwrap();
        assert!(pb::bytes(&fields, 3).is_none());
        assert_eq!(pb::text(&fields, 4).as_deref(), Some("你好"));
        assert!(pb::boolean(&fields, 5).is_none());
    }

    #[test]
    fn envelope_round_trips() {
        let body = b"\x08\x01\x10\x02";
        let framed = encode_envelope(MSG_SCREEN_CONFIG_CHANGED, body);
        assert_eq!(&framed[..5], &[5, 4, 0, 0, 0]);
        let (msg_type, payload) = decode_envelope(&framed).expect("decode envelope");
        assert_eq!(msg_type, MSG_SCREEN_CONFIG_CHANGED);
        assert_eq!(payload, body);
    }

    #[test]
    fn proto_screen_config_changed_decodes_real_fields() {
        let raw = ProtoScreenConfigurationChanged {
            session_id: 42,
            screen_id: 1,
            configuration: ScreenConfiguration::OnCreate as u32,
            ack: true,
            port: 37_214,
            width: 1220,
            height: 2712,
            support: true,
            full_screen: true,
            app_id: "com.android.launcher".to_owned(),
            is_landscape: false,
            app_name: String::new(),
        }
        .encode();
        let decoded = ProtoScreenConfigurationChanged::decode(&raw).expect("decode");
        assert_eq!(decoded.session_id, 42);
        assert_eq!(decoded.screen_id, 1);
        assert_eq!(decoded.port, 37_214);
        assert_eq!(decoded.width, 1220);
        assert_eq!(decoded.height, 2712);
        assert!(decoded.ack);
    }

    #[test]
    fn proto_mouse_encodes_wheel_direction_and_positive_magnitude() {
        let mouse = ProtoMouse {
            session_id: 7,
            screen_id: 0,
            action: MouseAction::WheelBackward,
            state: 0,
            x: 540,
            y: 960,
            scroll_delta: -3,
            event_time: 123_456,
        };
        for (action, delta, action_code, magnitude) in [
            (MouseAction::WheelForward, 3, 6, 3),
            (MouseAction::WheelBackward, -3, 7, 3),
            (MouseAction::WheelLeft, 2, 8, 2),
            (MouseAction::WheelRight, -2, 9, 2),
            (MouseAction::WheelBackward, i32::MIN, 7, i32::MAX),
        ] {
            let encoded = ProtoMouse {
                action,
                scroll_delta: delta,
                ..mouse
            }
            .encode();
            let fields = decode_pb_lenient(&encoded).expect("mouse pb");
            assert_eq!(pb::varint(&fields, 3), Some(action_code));
            assert_eq!(pb::varint(&fields, 5), Some(540));
            assert_eq!(varint_i32(&fields, 7), Some(magnitude));
        }
    }

    #[test]
    fn proto_finger_encodes_nested_coordinates() {
        let finger = ProtoFinger::single(7, 0, TouchAction::Down, 300, 700).encode();
        let f_fields = decode_pb_lenient(&finger).expect("finger pb");
        let coord = pb::bytes(&f_fields, 4).expect("coord bytes");
        let c_fields = decode_pb_lenient(coord).expect("coord pb");
        assert_eq!(varint_i32(&c_fields, 1), Some(300));
        assert_eq!(varint_i32(&c_fields, 2), Some(700));
        assert_eq!(varint_i32(&c_fields, 3), Some(0));
    }

    #[test]
    fn proto_finger_preserves_pointer_order_and_changed_index() {
        let coords = [
            FingerCoord {
                x: 100,
                y: 200,
                pointer_id: 3,
            },
            FingerCoord {
                x: 120,
                y: 250,
                pointer_id: 7,
            },
        ];
        for action in [0x105, 2, 0x106] {
            let frame = ProtoFinger::from_pointers(action, &coords).expect("two pointers");
            let fields = decode_pb_lenient(&frame.encode()).expect("finger pb");
            assert_eq!(pb::varint(&fields, 3), Some(u64::from(action)));
            assert_eq!(varint_i32(&fields, 7), Some(2));
            let pointer_ids: Vec<_> = fields
                .iter()
                .filter_map(|field| {
                    if let Field::Bytes(bytes) = &field.value
                        && field.number == 4
                    {
                        return varint_i32(&decode_pb_lenient(bytes).expect("coord pb"), 3);
                    }
                    None
                })
                .collect();
            assert_eq!(pointer_ids, [3, 7]);
        }
        assert!(ProtoFinger::from_pointers(0x205, &coords).is_none());
        assert!(ProtoFinger::from_pointers(2, &[coords[0], coords[0]]).is_none());
    }

    #[test]
    fn proto_screen_action_and_command_encode_cleanly() {
        let action = ProtoScreenAction {
            session_id: 9,
            screen_id: 0,
            action: ScreenActionKind::OpenMirrorScreen as u32,
            width: 1080,
            height: 2400,
            prepare_result: 1,
            is_support_display_adjust: true,
            ..ProtoScreenAction::default()
        };
        let encoded = action.encode();
        let decoded = ProtoScreenAction::decode(&encoded).expect("decode action");
        assert_eq!(decoded.session_id, 9);
        assert_eq!(decoded.action, ScreenActionKind::OpenMirrorScreen as u32);
        assert_eq!(decoded.prepare_result, 1);
        assert!(decoded.is_support_display_adjust);

        let cmd = ProtoCommand {
            screen_id: 1,
            down: true,
            command_type: CommandType::Back,
        }
        .encode();
        let c_fields = decode_pb_lenient(&cmd).expect("command pb");
        assert_eq!(pb::varint(&c_fields, 1), Some(1));
        assert_eq!(pb::varint(&c_fields, 2), Some(1));
        assert_eq!(pb::varint(&c_fields, 3), Some(1));
    }

    #[test]
    fn proto_value_changed_and_duo_screen_trust_round_trip() {
        let mut vc = Encoder::new();
        vc.varint(1, u64::from(value_changed_type::KEYGUARD_LOCK))
            .varint(2, 1)
            .varint(6, 1);
        let decoded_vc = ProtoValueChanged::decode(vc.as_slice()).expect("decode vc");
        assert_eq!(decoded_vc.value_type, value_changed_type::KEYGUARD_LOCK);
        assert_eq!(decoded_vc.screen_id, 1);
        assert!(decoded_vc.v_bool);

        let query = DuoScreenTrust::status_query(28_267_793).encode();
        let fields = decode_pb_lenient(&query).expect("status query pb");
        assert_eq!(pb::varint(&fields, 2), Some(28_267_793));
        let sa = decode_pb_lenient(pb::bytes(&fields, 3).expect("status_action")).expect("sa pb");
        assert_eq!(pb::varint(&sa, 1), Some(1));
        let methods: Vec<u64> = sa
            .iter()
            .filter_map(|f| match (f.number, &f.value) {
                (4, Field::Varint(v)) => Some(*v),
                _ => None,
            })
            .collect();
        assert_eq!(methods, vec![4, 5]);

        let mut auth = Encoder::new();
        auth.bytes(1, &[1]).varint(2, 2).varint(4, 1).varint(5, 1);
        let mut status_ev = Encoder::new();
        status_ev.varint(1, 0).bytes(4, auth.as_slice());
        let mut trust_ev = Encoder::new();
        trust_ev
            .varint(1, u64::from(trust_msg_type::STATUS_EVENT))
            .varint(2, 99)
            .bytes(4, status_ev.as_slice());
        let parsed = DuoScreenTrust::decode(trust_ev.as_slice()).expect("decode trust");
        assert_eq!(parsed.msg_type, trust_msg_type::STATUS_EVENT);
        let auth_st = parsed
            .status_event
            .expect("status_event")
            .auth
            .expect("auth");
        assert_eq!(auth_st.features, vec![1]);
        assert_eq!(auth_st.support_version, 2);
        assert_eq!(auth_st.enable_status, 1);
        assert_eq!(auth_st.bind_status, 1);
    }
}

#[cfg(test)]
mod app_tests {
    use super::{Encoder, ProtoValueChanged, RequestAppScreen, pb, recent_apps};

    #[test]
    fn pairs_recent_apps_in_phone_order() {
        let mut clip = Encoder::new();
        for (pkg, label) in [("com.test.b", "测试"), ("com.test.a", "Notes")] {
            clip.bytes(2, Encoder::new().text(2, pkg).bytes(4, b"icon").as_slice());
            clip.bytes(3, Encoder::new().text(2, label).as_slice());
        }
        let mut outer = Encoder::new();
        outer.bytes(1, clip.as_slice()).varint(2, 2);
        let apps = recent_apps(outer.as_slice()).unwrap();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].name, "测试");
        assert_eq!(apps[0].package, "com.test.b");
        assert_eq!(apps[1].package, "com.test.a");
        assert_eq!(apps[0].icon, b"icon");
    }

    #[test]
    fn keyboard_presence_is_scoped_to_display() {
        for connected in [true, false] {
            let data = ProtoValueChanged::input_device(7, connected);
            let value = ProtoValueChanged::decode(&data).unwrap();
            assert_eq!(value.value_type, 17);
            assert_eq!(value.screen_id, 7);
            assert_eq!(value.v_bool, connected);
        }
    }

    #[test]
    fn application_resize_addresses_child_and_changes_orientation() {
        let data = RequestAppScreen::application("com.test.app", Some(7), 1920, 1080).encode();
        let fields = pb::decode(&data).unwrap();
        assert_eq!(pb::varint(&fields, 2), Some(0));
        assert_eq!(pb::varint(&fields, 3), Some(1));
        assert_eq!(pb::varint(&fields, 7), Some(7));
        assert_eq!(pb::varint(&fields, 8), Some(0));
        assert_eq!(pb::varint(&fields, 11), Some(0));
        assert_eq!(pb::text(&fields, 4).unwrap(), "com.test.app");

        let tablet =
            RequestAppScreen::application_with_density("com.test.app", None, 1920, 1280, 280)
                .encode();
        let tablet_fields = pb::decode(&tablet).unwrap();
        assert_eq!(pb::varint(&tablet_fields, 1), Some(1));
        assert_eq!(pb::varint(&tablet_fields, 3), Some(0));
        assert_eq!(pb::varint(&tablet_fields, 5), Some(1920));
        assert_eq!(pb::varint(&tablet_fields, 6), Some(1280));
        assert_eq!(pb::varint(&tablet_fields, 8), Some(280));
        assert_eq!(pb::varint(&tablet_fields, 11), Some(280));
    }
}
