#ifndef MC_FFI_H
#define MC_FFI_H

#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

/**
 * Opaque handle owning a running native receiver and optional outbound clipboard
 * synchronization worker thread.
 */
typedef struct McServiceHandle McServiceHandle;

/**
 * Opaque handle owning a running PhoneMirror (秒享桌面) session.
 */
typedef struct McMirrorHandle McMirrorHandle;

/**
 * Opaque handle owning a running native phone camera streaming session.
 */
typedef struct McCameraHandle McCameraHandle;

/**
 * Callback receiving Annex-B H.264 (codec=0) or HEVC (codec=1) video access units.
 */
typedef void (*McMirrorVideoCallback)(
    const uint8_t *data,
    uintptr_t len,
    uint8_t codec,
    uint64_t pts_90khz,
    bool has_pts,
    bool is_keyframe,
    void *user_data);

/**
 * Callback for raw AAC-LC (codec=0) or interleaved S16LE PCM (codec=1).
 * The packet data is valid for the duration of the callback.
 */
typedef void (*McMirrorAudioCallback)(
    const uint8_t *data,
    uintptr_t len,
    uint8_t codec,
    uint32_t sample_rate,
    uint8_t channels,
    uint32_t frame_count,
    uint64_t pts_90khz,
    bool has_pts,
    void *user_data);

/**
 * Callback receiving JSON-encoded MirrorStateEvent updates.
 */
typedef void (*McMirrorStateCallback)(
    const char *state_json,
    void *user_data);

/**
 * Frees any heap-allocated UTF-8 JSON string returned by `mc_*` functions.
 * Passing NULL is a safe no-op.
 */
void mc_string_free(char *ptr);

/**
 * Returns the current Xiaomi account & certificate enrollment status as JSON:
 * `{"ok": { logged_in, source, user_id_masked, uid_hash_hex, cert_enrolled, did_short, did_long, account_path, cert_path }}`
 * or `{"error": "..."}`.
 */
char *mc_account_status(void);

/**
 * Starts a Xiaomi Passport QR login session.
 * Returns `{"ok": { login_url, qr_image_url, lp_url, qr_tips, timeout_secs }}`
 * or `{"error": "..."}`.
 */
char *mc_qr_login_start(void);

/**
 * Blocks on Passport long-polling until the user confirms the QR login on mobile.
 * Saves `account.json` under the per-user `mcl` configuration directory
 * (`%APPDATA%\mcl` on Windows, `~/.config/mcl` on macOS, mode 0600 on Unix)
 * and optionally enrolls Cert2/Cert3 into `identity.json` there.
 * Returns `{"ok": <account status>}` or `{"error": "..."}`.
 */
char *mc_qr_login_poll(const char *session_json, bool auto_enroll);

/**
 * Enrolls or refreshes Xiaomi-signed Cert2/Cert3 into `identity.json` under the
 * per-user `mcl` configuration directory.
 * Returns `{"ok": <account status>}` or `{"error": "..."}`.
 */
char *mc_cert_enroll(bool force);

/**
 * Removes saved standalone credentials (and optionally the device certificate bundle).
 * Returns `{"ok": <account status>}` or `{"error": "..."}`.
 */
char *mc_account_logout(bool remove_cert);

/**
 * Discovers nearby Xiaomi / Lyra devices via `_lyra-mdns._udp` within `timeout_ms`.
 * Returns `{"ok": [ { did, name, ip, port, uid_hash_hex, same_account }, ... ]}`
 * or `{"error": "..."}`.
 */
char *mc_discover_peers(uint32_t timeout_ms);

/* FC66 service bytes without UUID. Invalid adverts return NULL, otherwise free JSON with mc_string_free. */
char *mc_ble_parse_fc66(const uint8_t *data, size_t len);

/*
 * Peer policies/store/probe: operation = remembered, refresh, plan, load_file, save_file or probe.
 * A peer object is { did, name, ip, port, uid_hash_hex, same_account, source? } where source is
 * "manual" (confirmed IP:port probe), "connected" (accepted a connection) or omitted/"discovery".
 * Manual and connected endpoints outrank discovery when peers are merged or refreshed.
 * Free the JSON with mc_string_free.
 */
char *mc_peer_request(const char *request);

/* Clipboard retry/auto-connect policies: operation = apply or auto_connect. Free the JSON with mc_string_free. */
char *mc_clipboard_policy_request(const char *request);

/* Coalesced file-receive notification batcher: operation = push or poll. Free the JSON with mc_string_free. */
char *mc_file_notification_request(const char *request);

/* Shared notification preferences evaluation and history reducer. Free the JSON with mc_string_free. */
char *mc_notification_center_request(const char *request);

/* Selectable Lyra device identity options/set/enroll. Free the JSON with mc_string_free. */
char *mc_device_identity_request(const char *request);

/* Shared GitHub release version comparison & response evaluation. Free the JSON with mc_string_free. */
char *mc_update_request(const char *request);

/**
 * Probes a remembered `ip:port` directly via UDP/KCP `Hello` within `timeout_ms`.
 * Returns `{"ok": { did, name, ip, port, uid_hash_hex, same_account }}`
 * or `{"error": "..."}`.
 */
char *mc_probe_peer(const char *peer_addr, const char *device_name, uint32_t timeout_ms);

/**
 * Sends one or more local files to a nearby Xiaomi device.
 * `request_json`: `{ target?: string, device_name: string, files: string[], timeout_secs?: number, use_account?: boolean }`.
 * Returns `{"ok": { task_id, files_sent, total_bytes, peer_addr, peer_label }}`
 * or `{"error": "..."}`.
 */
char *mc_send_files(const char *request_json);

/**
 * Starts the native background receiver (`native-serve` equivalent) on a worker thread.
 * Optional notification_sync enables phone_notification_received and notification_sync_state_changed events (default false).
 * `config_json`: `{ device_name, inbox_dir, auto_accept, clipboard_enabled, notification_sync?, external_clipboard?, use_account, port }`.
 * On failure returns NULL and writes `{"error": "..."}` into `*out_error_json` (if non-NULL).
 */
McServiceHandle *mc_service_start(const char *config_json, char **out_error_json);

/**
 * Returns a monotonically increasing sequence number whenever status or queued events change.
 * Returning `0` indicates a NULL handle. Allows UI pollers to skip JSON work when idle.
 */
uint64_t mc_service_event_seq(const McServiceHandle *handle);

/**
 * Returns a JSON snapshot of the running service status:
 * `{"ok": { running, listen_port, did_short, uid_hash_hex, peer_did, peer_connected, mesh_synced, received_count, clipboard_active, clipboard_peer_addr, last_error }}`.
 */
char *mc_service_status(const McServiceHandle *handle);

/**
 * Drains and returns queued `NativeEvent` entries as a JSON array:
 * `{"ok": [ { kind: "...", ... }, ... ]}`.
 */
char *mc_service_poll_events(const McServiceHandle *handle);

/**
 * Starts proactive `00150323` Mesh / `universalClipboard` sync with `peer_addr` (`ip:port`).
 * Replaces any previous outbound clipboard session.
 */
char *mc_service_connect_clipboard(const McServiceHandle *handle, const char *peer_addr);

/**
 * Stops any active outbound clipboard synchronization session.
 */
char *mc_service_disconnect_clipboard(const McServiceHandle *handle);

/**
 * Ensures `notification-apps.json` exists in the per-user `mcl` configuration
 * directory with the default common
 * apps list and returns `{"ok": "<path>"}` or `{"error": "..."}`.
 */
char *mc_notification_config_path(void);

/** Queue a live subscription change. Returns false if the service is unavailable. */
bool mc_service_set_notification_sync(const McServiceHandle *handle, bool enabled);

/** Reloads `notification-apps.json` and updates active subscriptions. Returns false if unavailable. */
bool mc_service_reload_notification_config(const McServiceHandle *handle);

/** Enables or disables interactive computer-side approval for incoming file offers. */
bool mc_service_set_transfer_approval(const McServiceHandle *handle, bool require_approval);

/** Accepts or rejects a pending `file_transfer_approval_requested` offer. */
bool mc_service_respond_file_offer(const McServiceHandle *handle, uint64_t offer_id, bool accept);

/** Adds a verified same-account peer IP (or `ip:port`) to the unicast mDNS allowlist. */
bool mc_service_allow_peer_ip(const McServiceHandle *handle, const char *peer_ip);

/**
 * Pushes locally observed UTF-8 clipboard text into the running service without
 * spawning `pbpaste` / `osascript` subprocesses. Returns `{"ok": true}` or `{"error": "..."}`.
 */
char *mc_service_push_clipboard_text(const McServiceHandle *handle, const char *text);

/**
 * Updates local Touch ID capability and cached RSA-2048 PKCS#1 public key (hex)
 * advertised to peers via `com.xiaomi.trustservice:mitrustservice`.
 */
bool mc_service_update_trust_capability(
    const McServiceHandle *handle,
    const char *rsa_pub_pkcs1_hex,
    bool touch_id_available);

/**
 * Delivers the host's response to a queued `TrustAuthRequest` event (`bind` or `auth`).
 */
bool mc_service_submit_trust_response(
    const McServiceHandle *handle,
    uint64_t request_id,
    bool ok,
    const char *data_hex,
    int32_t error_code);

/**
 * Signals the service (and any outbound clipboard worker) to stop, joins threads,
 * withdraws mDNS advertisement, and frees the handle. Passing NULL is a safe no-op.
 */
void mc_service_stop(McServiceHandle *handle);

/**
 * Starts a native PhoneMirror (秒享桌面) session to a peer.
 * `options_json`: `{ target?: string, device_name?: string, width?: number, height?: number, use_account?: boolean, trust_rsa_pub_pkcs1_hex?: string, touch_id_available?: boolean }`.
 * On failure returns NULL and writes `{"error": "..."}` into `*out_error_json`.
 */
McMirrorHandle *mc_mirror_start(
    const char *options_json,
    McMirrorVideoCallback video_cb,
    McMirrorStateCallback state_cb,
    void *user_data,
    char **out_error_json);

/**
 * Starts a mirror session with an additional optional media audio callback.
 */
McMirrorHandle *mc_mirror_start_with_audio(
    const char *options_json,
    McMirrorVideoCallback video_cb,
    McMirrorAudioCallback audio_cb,
    McMirrorStateCallback state_cb,
    void *user_data,
    char **out_error_json);

/**
 * Compute the cross-platform pixel viewport and density for an application window
 * given its logical canvas size and scale mode (`"tablet"`, `"compact"`, `"high_res"`, `"native"`).
 * Free the returned JSON string with `mc_string_free`.
 */
char *mc_mirror_app_viewport_json(double logical_width, double logical_height, const char *scale_mode);

/** Resize the phone viewport associated with an application window using phone-default density. */
bool mc_mirror_resize_window(const McMirrorHandle *handle, uint32_t width, uint32_t height);

/** Resize the phone viewport and virtual display density (`0` = phone default) for an application window. */
bool mc_mirror_resize_window_with_density(
    const McMirrorHandle *handle, uint32_t width, uint32_t height, uint32_t density);

/** Read recent apps using the same target options as mc_mirror_start. */
char *mc_mirror_recent_apps(const char *options_json);

/* Queries same-account camera capabilities without activating a lens. */
char *mc_camera_capabilities(const char *options_json);

/* Explicitly request one lens, verify video frame receipt, then close and release it. */
char *mc_camera_test_lens(const char *options_json, uint32_t camera_id);

/**
 * Starts a live same-account native phone camera streaming session on `camera_id`
 * (pass `UINT32_MAX` to automatically choose the front lens or first available lens).
 * `video_cb` receives Annex-B H.264/HEVC access units; `state_cb` receives JSON
 * `CameraStreamEvent` updates. On failure returns NULL and writes `{"error": "..."}`
 * into `*out_error_json`.
 */
McCameraHandle *mc_camera_start(
    const char *options_json,
    uint32_t camera_id,
    McMirrorVideoCallback video_cb,
    McMirrorStateCallback state_cb,
    void *user_data,
    char **out_error_json);

/** Switches an active native camera stream to another advertised `camera_id`. */
bool mc_camera_switch_lens(const McCameraHandle *handle, uint32_t camera_id);

/** Enables or disables the loopback HTTP MPEG-TS stream (`127.0.0.1`) for OBS Media Source. */
bool mc_camera_set_local_stream(const McCameraHandle *handle, bool enabled);

/** Sets the camera framing mode: `"auto"`, `"portrait"`, or `"landscape"`. */
bool mc_camera_set_orientation_mode(const McCameraHandle *handle, const char *mode);

/** Advances manual clockwise rotation by 90 degrees (`0 -> 90 -> 180 -> 270 -> 0`). */
bool mc_camera_rotate_clockwise(const McCameraHandle *handle);

/** Resets manual camera rotation back to 0 degrees. */
bool mc_camera_reset_rotation(const McCameraHandle *handle);

/** Stops the native camera stream, releases phone camera hardware, and frees the handle. */
void mc_camera_stop(McCameraHandle *handle);

/** Open an app display. Empty package moves the foreground task. Stop the new handle separately. */
McMirrorHandle *mc_mirror_open_window(
    const McMirrorHandle *parent, const char *package,
    McMirrorVideoCallback video_cb, McMirrorAudioCallback audio_cb,
    McMirrorStateCallback state_cb, void *user_data, char **out_error_json);

/** Open an app display with an explicit initial pixel viewport and density (`0` = phone default). */
McMirrorHandle *mc_mirror_open_window_with_config(
    const McMirrorHandle *parent, const char *package,
    uint32_t width, uint32_t height, uint32_t density,
    McMirrorVideoCallback video_cb, McMirrorAudioCallback audio_cb,
    McMirrorStateCallback state_cb, void *user_data, char **out_error_json);

/**
 * Sends a mouse event (`action`: 0=LeftDown, 1=LeftUp, 2=RightDown, 3=RightUp, 4=DoubleClick, 5=Move, 6..9=Wheel).
 * Returns 0 on success or -1 on invalid handle/action.
 */
int32_t mc_mirror_send_mouse(McMirrorHandle *handle, int32_t action, int32_t x, int32_t y, int32_t scroll_delta);

/**
 * Sends a single-finger touch event (`action`: 0=Down, 1=Up, 2=Move, 3=Cancel).
 * Returns 0 on success or -1 on invalid handle/action.
 */
int32_t mc_mirror_send_touch(McMirrorHandle *handle, int32_t action, int32_t x, int32_t y);

typedef struct McMirrorTouchPoint {
    int32_t x;
    int32_t y;
    int32_t pointer_id;
} McMirrorTouchPoint;

/**
 * Sends an Android touch action and its complete pointer list (1–32 points).
 * For pointer down/up, the changed pointer index occupies bits 8 and above.
 * Returns 0 on success or -1 if invalid or disconnected.
 */
int32_t mc_mirror_send_touch_frame(
    McMirrorHandle *handle, uint32_t action, const McMirrorTouchPoint *points, size_t count);

/**
 * Sends a navigation command (`command_type`: 0=Home, 1=Back, 2=Menu).
 * Returns 0 on success or -1 on invalid handle/command.
 */
int32_t mc_mirror_send_command(McMirrorHandle *handle, int32_t command_type, bool down);

/**
 * Sends a keyboard key event or UTF-8 text input.
 * Returns 0 on success or -1 on invalid handle.
 */
int32_t mc_mirror_send_key(
    McMirrorHandle *handle,
    int32_t key_code,
    int32_t meta,
    bool down,
    const char *text_utf8);

/**
 * Sends a `duo.screen.ProtoDrag` event (`action`: 0=Start, 1=Enter, 2=Leave, 3=Move, 4=Drop, 5=Cancel, 6=Finish, 7=Shadow, 8=Acceptable, 9=Clean).
 * `payload_json` may be NULL or a JSON object `{ "files": [{ "path", "name", "size" }], "text": "..." }`.
 * Returns 0 on success or -1 on invalid handle/action/payload.
 */
int32_t mc_mirror_send_drag(
    McMirrorHandle *handle,
    uint64_t session_id,
    int32_t action,
    int32_t x,
    int32_t y,
    const char *payload_json);

/**
 * Sends a `Duo_Screen_Trust` action (`1 = bind`, `2 = unlock`) over the mirror control channel.
 */
bool mc_mirror_send_trust_action(McMirrorHandle *handle, uint32_t action, bool unlock_ui);

/**
 * Delivers a host Touch ID / RSA key response to the mirror session's embedded `MiTrustService`.
 */
bool mc_mirror_submit_trust_response(
    McMirrorHandle *handle,
    uint64_t request_id,
    bool ok,
    const char *data_hex,
    int32_t error_code);

/**
 * Updates cached RSA-2048 public key and Touch ID availability on the mirror session.
 */
bool mc_mirror_update_trust_capability(
    McMirrorHandle *handle,
    const char *rsa_pub_pkcs1_hex,
    bool touch_id_available);

/**
 * Stops the mirror session, joins all worker/RTSP threads, and frees the handle.
 * Passing NULL is a safe no-op.
 */
void mc_mirror_stop(McMirrorHandle *handle);

/** Returns the shared jitter buffer frame limit for the given sample rate. */
uint32_t mc_mirror_audio_max_queued_frames(uint32_t sample_rate);

/** Returns the shared maximum number of pending host audio submissions. */
uint32_t mc_mirror_audio_max_submissions(void);

/** Smoothly soft-limits normalized float PCM samples into (-1.0, 1.0) in place. */
void mc_mirror_audio_soft_limit_f32(float *samples, size_t count);

#ifdef __cplusplus
}
#endif

#endif /* MC_FFI_H */
