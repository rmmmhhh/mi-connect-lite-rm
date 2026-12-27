//! Xiaomi Passport QR login driven entirely inside the app.
//!
//! The QR code is rasterised locally from the login URL and drawn with GPUI
//! primitives, so no browser, console window or external image is involved.

use std::sync::{Arc, Mutex};
use std::thread;

use mc_identity::passport;

/// User agent shared by the login requests.
const USER_AGENT: &str = "HyperConnect/1.0";

/// A QR code rasterised as a row-major boolean grid (true = dark module).
#[derive(Debug, Clone)]
pub struct QrMatrix {
    /// Modules per side.
    pub width: usize,
    /// Row-major module flags.
    pub cells: Vec<bool>,
}

impl QrMatrix {
    /// One row of modules.
    #[must_use]
    pub fn row(&self, y: usize) -> &[bool] {
        &self.cells[y * self.width..(y + 1) * self.width]
    }

    /// Rasterises a QR code for the given payload.
    pub(crate) fn encode(payload: &str) -> Result<Self, String> {
        use qrcode::types::Color;
        let code =
            qrcode::QrCode::with_error_correction_level(payload.as_bytes(), qrcode::EcLevel::L)
                .map_err(|error| format!("无法生成二维码：{error}"))?;
        let width = code.width();
        let cells = code
            .to_colors()
            .into_iter()
            .map(|color| color == Color::Dark)
            .collect();
        Ok(Self { width, cells })
    }
}

/// Progress reported by the login worker.
#[derive(Debug, Clone)]
pub enum LoginEvent {
    /// The QR code is ready to display.
    Qr {
        /// Rasterised code.
        matrix: QrMatrix,
        /// Server-provided prompt text.
        tips: String,
    },
    /// Cert2/Cert3 enrollment is running (same-account trust setup).
    Enrolling,
    /// The phone confirmed and the account was stored.
    Done {
        /// Masked account id.
        user: String,
        /// Short device id issued with the certificates.
        did: String,
    },
    /// A legacy MacBook-typed certificate was automatically replaced with the
    /// current platform type using the already stored account session.
    IdentityMigrated {
        /// Masked account id.
        user: String,
        /// Short device id issued with the new platform-typed certificates.
        did: String,
    },
    /// Automatic identity migration could not reach the enrollment service.
    MigrationFailed(String),
    /// The login could not complete.
    Failed(String),
}

/// Re-enrolls an existing certificate when its Xiaomi-signed type does not
/// match the active selected `lyraDeviceType`. Runs on a background thread
/// using the stored account session; does nothing when no mismatch exists.
pub fn migrate_platform_identity_if_needed(
    events: Arc<Mutex<Vec<(usize, LoginEvent)>>>,
    generation: usize,
    on_change: Arc<dyn Fn() + Send + Sync>,
) {
    let expected = mc_proto::platform::lyra_device_type();
    let cert_path = mc_identity::cloud_cert::IdentityCertBundle::default_path();
    let Ok(bundle) = mc_identity::cloud_cert::IdentityCertBundle::load(&cert_path) else {
        return;
    };
    if bundle.device_type == u32::from(expected) {
        return;
    }
    enroll_identity_for_device_type(expected, events, generation, on_change);
}

/// Enrolls a fresh Xiaomi-signed `Cert2`/`Cert3` bundle for `device_type` on a
/// background thread using the stored account session.
pub fn enroll_identity_for_device_type(
    device_type: u8,
    events: Arc<Mutex<Vec<(usize, LoginEvent)>>>,
    generation: usize,
    on_change: Arc<dyn Fn() + Send + Sync>,
) {
    let expected = u32::from(mc_proto::platform::set_lyra_device_type(device_type));
    let cert_path = mc_identity::cloud_cert::IdentityCertBundle::default_path();
    let account_path = mc_identity::account::StoredAccount::default_path();
    let Ok(stored) = mc_identity::account::StoredAccount::load(&account_path) else {
        return;
    };
    let _ = thread::Builder::new()
        .name("mcl-identity-migrate".to_owned())
        .spawn(move || {
            push(&events, generation, LoginEvent::Enrolling);
            let outcome = (|| -> Result<String, String> {
                let cloud_session =
                    mc_identity::cloud_cert::CloudSession::from_stored_account(&account_path)
                        .map_err(|error| format!("无法建立云端会话：{error}"))?;
                let renewed = mc_identity::cloud_cert::enroll_device_certs_with_type(
                    mc_identity::cloud_cert::DEFAULT_CLOUD_ORIGIN,
                    &cloud_session,
                    expected,
                )
                .map_err(|error| format!("设备身份重新签发失败：{error}"))?;
                if renewed.device_type != expected {
                    return Err(format!(
                        "设备身份类型仍为 {}，期望 {expected}",
                        renewed.device_type
                    ));
                }
                renewed
                    .save(&cert_path)
                    .map_err(|error| format!("无法保存新证书：{error}"))?;
                Ok(renewed.did_short)
            })();
            match outcome {
                Ok(did) => push(
                    &events,
                    generation,
                    LoginEvent::IdentityMigrated {
                        user: mask(&stored.user_id),
                        did,
                    },
                ),
                Err(error) => push(&events, generation, LoginEvent::MigrationFailed(error)),
            }
            on_change();
        });
}

/// Runs the QR login flow on a background thread.
///
/// `generation` tags every event so the UI can discard results from stale
/// threads after the user cancels or retries.
pub fn start(
    events: Arc<Mutex<Vec<(usize, LoginEvent)>>>,
    generation: usize,
    on_change: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = thread::Builder::new()
        .name("mcl-login".to_owned())
        .spawn(move || {
            let outcome = run(&events, generation);
            if let Err(error) = outcome {
                push(&events, generation, LoginEvent::Failed(error));
            }
            on_change();
        });
}

/// Fetches the session, publishes the QR and waits for the phone.
fn run(events: &Arc<Mutex<Vec<(usize, LoginEvent)>>>, generation: usize) -> Result<(), String> {
    let session = passport::start_qr_login(
        passport::PASSPORT_ORIGIN,
        mc_identity::tokens::SID_LYRA,
        USER_AGENT,
    )
    .map_err(|error| format!("无法创建登录会话：{error}"))?;

    // `login_url` is the payload Xiaomi renders inside its own login QR
    // (verified against the `pass/qr/login?ticket=` page's embedded image):
    // scanning it with the HyperOS account scanner raises the native
    // confirmation prompt. Scanning it with WeChat/MiHome/camera does nothing —
    // only the Xiaomi account scanner understands this flow.
    let matrix = QrMatrix::encode(&session.login_url)?;
    push(
        events,
        generation,
        LoginEvent::Qr {
            matrix,
            tips: session.qr_tips.clone(),
        },
    );

    let result = passport::poll_qr_login(&session, USER_AGENT)
        .map_err(|error| format!("等待确认失败：{error}"))?;

    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let stored = mc_identity::account::StoredAccount {
        user_id: result.user_id,
        c_user_id: result.c_user_id,
        pass_token: result.pass_token,
        device_id: passport::generate_passport_device_id(),
        logged_in_at_unix: now_unix,
    };
    stored
        .save(&mc_identity::account::StoredAccount::default_path())
        .map_err(|error| format!("无法保存账号：{error}"))?;

    // Same-account discovery requires Xiaomi-signed Cert2/Cert3. Reuse an
    // existing bundle only when its enrolled type matches this platform;
    // a legacy Windows cert (14) is re-enrolled as OtherPc (21), generating a
    // fresh keypair/Did that Hello and the Cert3 CN both advertise.
    let cert_path = mc_identity::cloud_cert::IdentityCertBundle::default_path();
    let expected_device_type = u32::from(mc_proto::platform::lyra_device_type());
    let existing = mc_identity::cloud_cert::IdentityCertBundle::load(&cert_path)
        .ok()
        .filter(|bundle| bundle.device_type == expected_device_type);
    let did = match existing {
        Some(bundle) => bundle.did_short.clone(),
        None => {
            push(events, generation, LoginEvent::Enrolling);
            let account_path = mc_identity::account::StoredAccount::default_path();
            let cloud_session =
                mc_identity::cloud_cert::CloudSession::from_stored_account(&account_path)
                    .map_err(|error| format!("无法建立云端会话：{error}"))?;
            let bundle = mc_identity::cloud_cert::enroll_device_certs(
                mc_identity::cloud_cert::DEFAULT_CLOUD_ORIGIN,
                &cloud_session,
            )
            .map_err(|error| format!("证书签发失败：{error}"))?;
            bundle
                .save(&cert_path)
                .map_err(|error| format!("无法保存证书：{error}"))?;
            bundle.did_short.clone()
        }
    };

    push(
        events,
        generation,
        LoginEvent::Done {
            user: mask(&stored.user_id),
            did,
        },
    );
    Ok(())
}

/// Queues one tagged event for the UI thread.
fn push(events: &Arc<Mutex<Vec<(usize, LoginEvent)>>>, generation: usize, event: LoginEvent) {
    if let Ok(mut queue) = events.lock() {
        queue.push((generation, event));
    }
}

/// Masks an account id so it can be shown without exposing it fully.
fn mask(value: &str) -> String {
    if value.len() <= 4 {
        return "****".to_owned();
    }
    let head = &value[..2];
    let tail = &value[value.len() - 2..];
    format!("{head}****{tail}")
}

/// Masked display name of the stored account (`None` when signed out).
///
/// Mirrors `mask()` so the panel and the log agree on the rendered name.
#[must_use]
pub fn masked_account_name() -> Option<String> {
    let path = mc_identity::account::StoredAccount::default_path();
    let account = mc_identity::account::StoredAccount::load(&path).ok()?;
    Some(mask(&account.user_id))
}
#[cfg(test)]
mod network_tests {
    use super::*;

    /// Real-network smoke test: Xiaomi Passport must hand us a QR session
    /// from Windows exactly like it does from macOS. Skipped with
    /// `--ignored` off; run explicitly via `cargo test -- --ignored`.
    #[test]
    #[ignore = "requires internet access to account.xiaomi.com"]
    fn passport_issues_a_qr_session_from_windows() {
        let session = passport::start_qr_login(
            passport::PASSPORT_ORIGIN,
            mc_identity::tokens::SID_LYRA,
            USER_AGENT,
        )
        .expect("start_qr_login should succeed on Windows");
        assert!(
            session.login_url.contains("longPolling/login"),
            "login_url: {}",
            session.login_url
        );
        assert!(
            session.qr_image_url.starts_with("https://"),
            "qr image: {}",
            session.qr_image_url
        );
        assert!(!session.lp_url.is_empty());
        assert!(session.timeout_secs >= 30);
    }
}
#[cfg(test)]
mod qr_tests {
    use super::QrMatrix;

    #[test]
    fn encodes_a_typical_login_url() {
        let url = concat!(
            "https://account.xiaomi.com/longPolling/login?",
            "qr=abc123&qs=%3FbizDevice%3D1%26sid%3Dlyra&callback=https%3A%2F%2Faccount.xiaomi.com"
        );
        let matrix = QrMatrix::encode(url).expect("login URL must rasterise");
        assert!(matrix.width >= 21, "QR must be at least version 1");
        assert_eq!(matrix.cells.len(), matrix.width * matrix.width);
        // Every row slices cleanly and has the full module count.
        for y in 0..matrix.width {
            assert_eq!(matrix.row(y).len(), matrix.width);
        }
    }

    #[test]
    fn finder_patterns_are_dark() {
        let matrix = QrMatrix::encode("https://account.xiaomi.com/x").expect("rasterise");
        // The three finder patterns start with a dark corner module.
        assert!(matrix.row(0)[0], "top-left finder corner must be dark");
        assert!(
            matrix.row(0)[matrix.width - 1],
            "top-right finder corner must be dark"
        );
        assert!(
            matrix.row(matrix.width - 1)[0],
            "bottom-left finder corner must be dark"
        );
    }
}
