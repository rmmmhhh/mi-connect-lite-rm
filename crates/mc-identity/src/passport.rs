//! The passport exchange that turns an account into a service token.
//!
//! Xiaomi's account service hands out a short-lived "service token" per service
//! id (`sid`) in two steps:
//!
//! 1. `GET {origin}/pass/serviceLogin?_locale=zh_CN&_snsNone=true&sid=<sid>&_json=true`
//!    with the account cookies. The body is JSON behind an `&&&START&&&` marker
//!    and carries `code`, `location`, `ssecurity` and `nonce`.
//! 2. `GET {location}&clientSign=<sign>&_userIdNeedEncrypt=true`, where `sign` is
//!    the base64 SHA-1 of `nonce=<nonce>&<ssecurity>`. The reply sets a
//!    `<sid>_serviceToken` cookie.
//!
//! The same account also signs ordinary API calls with an AES-CBC encrypted
//! parameter blob and an SHA-1 signature over the request, which
//! [`encrypt_param`] and [`api_signature`] implement.
//!
//! Nothing in this module performs I/O. It builds URLs, headers and signatures,
//! and parses what comes back, so all of it can be tested without a network or an
//! account — which matters, because exercising it for real spends a live
//! credential.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit};

/// Where the passport endpoints live.
pub const PASSPORT_ORIGIN: &str = "https://account.xiaomi.com";

/// Marker the account service puts in front of its JSON bodies.
pub const BODY_PREFIX: &str = "&&&START&&&";

/// Default locale sent to the passport endpoint.
pub const LOCALE: &str = "zh_CN";

/// Fixed IV used for parameter encryption.
pub const PARAM_IV: &[u8; 16] = b"0102030405060708";

/// Something that went wrong in the passport exchange.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PassportError {
    /// The reply body was not JSON after the marker was stripped.
    #[error("service login reply is not JSON: {0}")]
    BadJson(String),
    /// The reply carried no redirect location, so the exchange cannot proceed.
    #[error("service login reply has no redirect location (code {0})")]
    NoLocation(i64),
    /// The redirect location was not a usable URL.
    #[error("redirect location is not a URL")]
    BadLocation,
    /// The security secret was not 16 or 32 bytes, so no AES mode fits.
    #[error("ssecurity is {0} bytes, expected 16 or 32")]
    BadSecretLength(usize),
    /// Padding was wrong while decrypting an encrypted parameter.
    #[error("encrypted parameter could not be decrypted")]
    Decrypt,
    /// A network call failed.
    #[error("request failed: {0}")]
    Http(String),
    /// The exchange completed but no service token came back.
    #[error("the account service returned no service token")]
    NoToken,
    /// Passport QR login returned an error or expired before confirmation.
    #[error("QR login failed or expired: {0}")]
    QrLogin(String),
}

/// The cookie set the account service expects on every call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountCookies {
    /// Numeric account id.
    pub user_id: String,
    /// The `cUserId` value the service assigned.
    pub c_user_id: String,
    /// The account pass token.
    pub pass_token: String,
    /// This machine's account device id.
    pub device_id: String,
}

impl AccountCookies {
    /// Builds the `Cookie` header value.
    ///
    /// `uDevId` is the base64 SHA-1 of the user id followed by the device id,
    /// included whenever a device id is present.
    #[must_use]
    pub fn header(&self) -> String {
        let mut parts = Vec::new();
        if !self.pass_token.is_empty() {
            parts.push(format!("passToken={}", self.pass_token));
        }
        if !self.user_id.is_empty() {
            parts.push(format!("userId={}", self.user_id));
        }
        if !self.c_user_id.is_empty() {
            parts.push(format!("cUserId={}", self.c_user_id));
        }
        if !self.device_id.is_empty() {
            parts.push(format!("deviceId={}", self.device_id));
            parts.push(format!(
                "uDevId={}",
                BASE64.encode(sha1_bytes(
                    format!("{}{}", self.user_id, self.device_id).as_bytes()
                ))
            ));
        }
        parts.push(format!("locale={LOCALE}"));
        parts.join("; ")
    }
}

/// The useful part of a `serviceLogin` reply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceLogin {
    /// Result code; `0` means the request was understood.
    pub code: i64,
    /// Redirect location for step two.
    pub location: String,
    /// Secret the second step signs with.
    pub ssecurity: String,
    /// Nonce the second step signs with.
    pub nonce: String,
}

/// Builds the step-one URL for a service id.
#[must_use]
pub fn service_login_url(origin: &str, sid: &str) -> String {
    let origin = origin.trim_end_matches('/');
    format!("{origin}/pass/serviceLogin?_locale={LOCALE}&_snsNone=true&sid={sid}&_json=true")
}

/// Strips the `&&&START&&&` marker from a reply body.
#[must_use]
pub fn strip_prefix(body: &str) -> &str {
    body.strip_prefix(BODY_PREFIX).unwrap_or(body)
}

/// Parses a step-one reply body.
pub fn parse_service_login(body: &str) -> Result<ServiceLogin, PassportError> {
    let cleaned = strip_prefix(body.trim());
    let value: serde_json::Value =
        serde_json::from_str(cleaned).map_err(|error| PassportError::BadJson(error.to_string()))?;

    let text = |key: &str| -> Option<String> {
        match value.get(key) {
            Some(serde_json::Value::String(text)) => Some(text.clone()),
            Some(serde_json::Value::Number(number)) => Some(number.to_string()),
            _ => None,
        }
    };
    let code = value
        .get("code")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    Ok(ServiceLogin {
        code,
        location: text("location").unwrap_or_default(),
        ssecurity: text("ssecurity").unwrap_or_default(),
        nonce: text("nonce").unwrap_or_default(),
    })
}

/// The `clientSign` value for step two: base64 SHA-1 of
/// `nonce=<nonce>&<ssecurity>`.
#[must_use]
pub fn client_sign(nonce: &str, ssecurity: &str) -> String {
    BASE64.encode(sha1_bytes(format!("nonce={nonce}&{ssecurity}").as_bytes()))
}

/// Appends `clientSign` and `_userIdNeedEncrypt` to the redirect location.
///
/// The signature is percent-encoded because base64 contains `+` and `/`.
pub fn redirect_url(location: &str, nonce: &str, ssecurity: &str) -> Result<String, PassportError> {
    let mut url = url::Url::parse(location).map_err(|_| PassportError::BadLocation)?;
    url.query_pairs_mut()
        .append_pair("clientSign", &client_sign(nonce, ssecurity))
        .append_pair("_userIdNeedEncrypt", "true");
    Ok(url.into())
}

/// Finds the service token in a set of `Set-Cookie` header values.
///
/// The account service names the cookie `<cUserId>_serviceToken`, or a bare
/// `serviceToken`, or `<sid>_serviceToken` in legacy responses; all three are
/// tried.
#[must_use]
pub fn service_token_from_cookies<'a, I>(cookies: I, sid: &str, c_user_id: &str) -> Option<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let names = [
        format!("{c_user_id}_serviceToken"),
        format!("{sid}_serviceToken"),
        "serviceToken".to_owned(),
    ];
    let mut fallback = None;
    for header in cookies {
        for piece in header.split(';') {
            let piece = piece.trim();
            let Some((name, value)) = piece.split_once('=') else {
                continue;
            };
            if names[0] == name || names[1] == name {
                return Some(value.to_owned());
            }
            if name == names[2] {
                fallback = Some(value.to_owned());
            }
        }
    }
    fallback
}

/// Encrypts one API parameter with the account secret.
///
/// AES-CBC with the secret as key, [`PARAM_IV`] as IV, PKCS#7 padding, base64 out.
pub fn encrypt_param(plaintext: &str, ssecurity: &str) -> Result<String, PassportError> {
    let key = BASE64
        .decode(ssecurity)
        .map_err(|_| PassportError::BadSecretLength(0))?;
    let cipher = match key.len() {
        16 => cbc::Encryptor::<aes::Aes128>::new_from_slices(&key, PARAM_IV)
            .map_err(|_| PassportError::BadSecretLength(key.len()))?
            .encrypt_padded_vec::<Pkcs7>(plaintext.as_bytes()),
        32 => cbc::Encryptor::<aes::Aes256>::new_from_slices(&key, PARAM_IV)
            .map_err(|_| PassportError::BadSecretLength(key.len()))?
            .encrypt_padded_vec::<Pkcs7>(plaintext.as_bytes()),
        other => return Err(PassportError::BadSecretLength(other)),
    };
    Ok(BASE64.encode(cipher))
}

/// Reverses [`encrypt_param`], which the tests use to prove the encryption.
pub fn decrypt_param(ciphertext: &str, ssecurity: &str) -> Result<String, PassportError> {
    let key = BASE64
        .decode(ssecurity)
        .map_err(|_| PassportError::BadSecretLength(0))?;
    let data = BASE64
        .decode(ciphertext.trim())
        .map_err(|_| PassportError::Decrypt)?;
    let plain = match key.len() {
        16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(&key, PARAM_IV)
            .map_err(|_| PassportError::BadSecretLength(key.len()))?
            .decrypt_padded_vec::<Pkcs7>(&data),
        32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(&key, PARAM_IV)
            .map_err(|_| PassportError::BadSecretLength(key.len()))?
            .decrypt_padded_vec::<Pkcs7>(&data),
        other => return Err(PassportError::BadSecretLength(other)),
    }
    .map_err(|_| PassportError::Decrypt)?;
    String::from_utf8(plain).map_err(|_| PassportError::Decrypt)
}

/// The signature the account service checks on ordinary API calls: base64 SHA-1
/// of `METHOD&path&k=v&...&<ssecurity>`, with keys sorted and `_`-prefixed
/// parameters included verbatim.
#[must_use]
pub fn api_signature(
    method: &str,
    path: &str,
    params: &[(String, String)],
    ssecurity: &str,
) -> String {
    let mut sorted: Vec<&(String, String)> = params.iter().collect();
    sorted.sort_by(|left, right| left.0.cmp(&right.0));
    let mut parts = vec![method.to_ascii_uppercase(), path.to_owned()];
    for (key, value) in sorted {
        if key == "_nonce" {
            continue;
        }
        parts.push(format!("{key}={value}"));
    }
    parts.push(ssecurity.to_owned());
    BASE64.encode(sha1_bytes(parts.join("&").as_bytes()))
}

fn sha1_bytes(input: &[u8]) -> Vec<u8> {
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(input);
    hasher.finalize().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 16-byte secret, base64 encoded, standing in for a real `ssecurity`.
    const SECRET: &str = "MDEyMzQ1Njc4OWFiY2RlZg==";

    #[test]
    fn step_one_url_matches_the_vendor_shape() {
        let url = service_login_url(PASSPORT_ORIGIN, "miclaw");
        assert_eq!(
            url,
            "https://account.xiaomi.com/pass/serviceLogin?_locale=zh_CN&_snsNone=true&sid=miclaw&_json=true"
        );
        // A trailing slash on the origin must not double up.
        assert!(service_login_url("https://account.xiaomi.com/", "x").contains("com/pass"));
    }

    #[test]
    fn body_prefix_is_stripped() {
        assert_eq!(strip_prefix("&&&START&&&{\"a\":1}"), "{\"a\":1}");
        assert_eq!(strip_prefix("{\"a\":1}"), "{\"a\":1}");
    }

    #[test]
    fn parses_a_service_login_reply() {
        let body = "&&&START&&&{\"code\":0,\"location\":\"https://account.xiaomi.com/fe/service/login?_json=true\",\"ssecurity\":\"abc\",\"nonce\":123456}";
        let login = parse_service_login(body).expect("parses");
        assert_eq!(login.code, 0);
        assert!(login.location.contains("service/login"));
        assert_eq!(login.ssecurity, "abc");
        // Nonces arrive as numbers but are signed as text.
        assert_eq!(login.nonce, "123456");
    }

    #[test]
    fn reports_a_reply_without_a_location() {
        let login = parse_service_login("&&&START&&&{\"code\":70016}").expect("parses");
        assert_eq!(login.code, 70016);
        assert_eq!(login.location.len(), 0);
        assert_eq!(
            redirect_url("", &login.nonce, &login.ssecurity),
            Err(PassportError::BadLocation)
        );
    }

    #[test]
    fn rejects_a_non_json_reply() {
        assert!(matches!(
            parse_service_login("&&&START&&&<html>"),
            Err(PassportError::BadJson(_))
        ));
    }

    #[test]
    fn client_sign_is_base64_sha1_of_the_documented_string() {
        // Computed independently: SHA-1 of "nonce=42&abc".
        let expected = {
            use sha1::{Digest, Sha1};
            let mut hasher = Sha1::new();
            hasher.update(b"nonce=42&abc");
            BASE64.encode(hasher.finalize())
        };
        assert_eq!(client_sign("42", "abc"), expected);
    }

    #[test]
    fn redirect_url_keeps_existing_parameters_and_encodes_the_signature() {
        let url = redirect_url(
            "https://account.xiaomi.com/fe/service/login?_json=true&sid=miclaw",
            "42",
            "abc",
        )
        .expect("builds");
        assert!(url.contains("_json=true"));
        assert!(url.contains("sid=miclaw"));
        assert!(url.contains("clientSign="));
        assert!(url.contains("_userIdNeedEncrypt=true"));
        // The signature is percent-encoded, never raw base64.
        let sign = client_sign("42", "abc");
        assert!(!url.contains(&format!("clientSign={sign}")));
    }

    #[test]
    fn cookie_header_includes_derived_device_hash() {
        let cookies = AccountCookies {
            user_id: "2400000000".to_owned(),
            c_user_id: "cuser".to_owned(),
            pass_token: "token".to_owned(),
            device_id: "device".to_owned(),
        };
        let header = cookies.header();
        assert!(header.contains("passToken=token"));
        assert!(header.contains("userId=2400000000"));
        assert!(header.contains("cUserId=cuser"));
        assert!(header.contains("deviceId=device"));
        let expected = BASE64.encode(sha1_bytes(b"2400000000device"));
        assert!(header.contains(&format!("uDevId={expected}")));
        assert!(header.contains("locale=zh_CN"));
    }

    #[test]
    fn cookie_header_skips_absent_values() {
        let header = AccountCookies::default().header();
        assert_eq!(header, "locale=zh_CN");
    }

    #[test]
    fn finds_both_service_token_cookie_spellings() {
        assert_eq!(
            service_token_from_cookies(
                ["other=1; miclaw_serviceToken=abc; Path=/"],
                "miclaw",
                "cuser"
            ),
            Some("abc".to_owned())
        );
        assert_eq!(
            service_token_from_cookies(["serviceToken=xyz"], "miclaw", "cuser"),
            Some("xyz".to_owned())
        );
        assert_eq!(
            service_token_from_cookies(["other=1"], "miclaw", "cuser"),
            None
        );
        // The cUserId-prefixed name is what the account service actually sets.
        assert_eq!(
            service_token_from_cookies(["other=1; abc123_serviceToken=real"], "miclaw", "abc123"),
            Some("real".to_owned())
        );
        // The prefixed name wins over the bare one.
        assert_eq!(
            service_token_from_cookies(
                ["serviceToken=plain; miclaw_serviceToken=prefixed"],
                "miclaw",
                "cuser"
            ),
            Some("prefixed".to_owned())
        );
    }

    /// Reference vectors for AES-128-CBC parameter encryption using `PARAM_IV`
    /// and PKCS#7 padding.
    #[test]
    fn parameter_encryption_matches_reference_vectors() {
        const SECRET_32: &str = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
        let cases = [
            ("", "druKoo/VUrppfwp5XKsJyg=="),
            ("2400000000", "aHeN2pG5m1LMCY0kwMa45Q=="),
            ("hello world", "x81UkTuFebpVfUlU3dQspw=="),
            (
                "\u{4e2d}\u{6587}\u{53c2}\u{6570}",
                "XDQbsMYVgy2uaB8zsLMUkQ==",
            ),
        ];
        for (plaintext, expected) in cases {
            assert_eq!(
                encrypt_param(plaintext, SECRET).expect("encrypts"),
                expected,
                "plaintext {plaintext:?}"
            );
        }
        // The same plaintext under a 32-byte secret must select AES-256.
        assert_eq!(
            encrypt_param("hello world", SECRET_32).expect("encrypts"),
            "8oc9x9ATmAZHsMe+cU03Mw=="
        );
    }

    #[test]
    fn parameter_encryption_round_trips() {
        for plaintext in ["", "2400000000", "hello world", "中文参数"] {
            let encrypted = encrypt_param(plaintext, SECRET).expect("encrypts");
            assert_ne!(encrypted, plaintext);
            assert_eq!(
                decrypt_param(&encrypted, SECRET).expect("decrypts"),
                plaintext
            );
        }
    }

    #[test]
    fn parameter_encryption_rejects_a_wrong_secret_length() {
        let twelve_bytes = BASE64.encode([0_u8; 12]);
        assert_eq!(
            encrypt_param("x", &twelve_bytes),
            Err(PassportError::BadSecretLength(12))
        );
    }

    #[test]
    fn api_signature_sorts_parameters_and_covers_the_secret() {
        let params = vec![
            ("b".to_owned(), "2".to_owned()),
            ("a".to_owned(), "1".to_owned()),
            ("_nonce".to_owned(), "skip".to_owned()),
        ];
        let signature = api_signature("get", "/path", &params, "secret");
        let expected = {
            use sha1::{Digest, Sha1};
            let mut hasher = Sha1::new();
            hasher.update(b"GET&/path&a=1&b=2&secret");
            BASE64.encode(hasher.finalize())
        };
        assert_eq!(signature, expected);
    }
}

/// A service token and the cookies that came with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceToken {
    /// The token itself.
    pub token: String,
    /// The `cUserId` the account service assigned, when it sent one.
    pub c_user_id: Option<String>,
    /// The account secret the same reply carried. The bind signature is computed
    /// over it, so the two must come from one exchange.
    pub ssecurity: String,
}

impl ServiceToken {
    /// Renders the token's length instead of the token.
    #[must_use]
    pub fn len(&self) -> usize {
        self.token.len()
    }

    /// Whether the token is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.token.is_empty()
    }
}

/// Runs the two-step exchange and returns the service token for `sid`.
///
/// This performs network I/O and spends the supplied credential, which is why
/// nothing calls it automatically: it sits behind an explicit command.
pub fn fetch_service_token(
    origin: &str,
    sid: &str,
    cookies: &AccountCookies,
    user_agent: &str,
) -> Result<ServiceToken, PassportError> {
    let agent: ureq::Agent = crate::http_agent_builder(user_agent).build().into();

    // Step one: ask for a redirect location plus the signing material.
    let step_one = agent
        .get(service_login_url(origin, sid))
        .header("Cookie", cookies.header())
        .call()
        .map_err(|error| PassportError::Http(error.to_string()))?;
    let c_user_id = header_values(&step_one, "set-cookie")
        .iter()
        .find_map(|value| cookie_value(value, "cUserId"));
    let body = step_one
        .into_body()
        .read_to_string()
        .map_err(|error| PassportError::Http(error.to_string()))?;
    let login = parse_service_login(&body)?;
    if login.location.is_empty() {
        return Err(PassportError::NoLocation(login.code));
    }

    // Step two: fetch the redirect, signed with the nonce and secret.
    let signed = redirect_url(&login.location, &login.nonce, &login.ssecurity)?;
    let step_two = agent
        .get(&signed)
        .call()
        .map_err(|error| PassportError::Http(error.to_string()))?;
    let headers = header_values(&step_two, "set-cookie");
    let effective_c_user_id = c_user_id
        .clone()
        .unwrap_or_else(|| cookies.c_user_id.clone());
    let token = service_token_from_cookies(
        headers.iter().map(String::as_str),
        sid,
        &effective_c_user_id,
    )
    .ok_or(PassportError::NoToken)?;

    Ok(ServiceToken {
        token,
        c_user_id,
        ssecurity: login.ssecurity,
    })
}

/// All values of a response header, as owned strings.
fn header_values(response: &ureq::http::Response<ureq::Body>, name: &str) -> Vec<String> {
    response
        .headers()
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok().map(str::to_owned))
        .collect()
}

/// Extracts one cookie value from a `Set-Cookie` header value.
fn cookie_value(header: &str, name: &str) -> Option<String> {
    for piece in header.split(';') {
        let piece = piece.trim();
        let Some((key, value)) = piece.split_once('=') else {
            continue;
        };
        if key == name {
            return Some(value.to_owned());
        }
    }
    None
}

/// Dynamic `callback` and `qs` parameters returned by unauthenticated `serviceLogin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrLoginParams {
    /// Service callback URL required by `longPolling/loginUrl`.
    pub callback: String,
    /// Encoded query-string parameter (`qs`) required by `longPolling/loginUrl`.
    pub qs: String,
}

/// Active Xiaomi Passport QR login session waiting for mobile confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrLoginSession {
    /// URL encoded inside the QR code (`https://*.account.xiaomi.com/longPolling/login?...`).
    pub login_url: String,
    /// Phone-side QR payload (`.../pass/qr/login?ticket=...`): the URL the
    /// phone must open to reach the confirmation prompt. (Named after the
    /// server's `qr` JSON key.)
    pub qr_image_url: String,
    /// Long-polling endpoint that resolves once the user scans and confirms.
    pub lp_url: String,
    /// Localized prompt text returned by Passport.
    pub qr_tips: String,
    /// Server-advertised QR expiry timeout in seconds.
    pub timeout_secs: u64,
}

/// Credentials returned by Passport once the user confirms a QR login on their phone.
#[derive(Clone, PartialEq, Eq)]
pub struct QrLoginResult {
    /// Numeric Xiaomi account id.
    pub user_id: String,
    /// Encrypted user id (`cUserId`), when returned.
    pub c_user_id: Option<String>,
    /// Passport `passToken` suitable for minting service tokens.
    pub pass_token: String,
    /// Optional `ssecurity` secret returned directly by the long-poll reply.
    pub ssecurity: Option<String>,
    /// Optional `nonce` returned directly by the long-poll reply.
    pub nonce: Option<u64>,
    /// Optional redirect `location` returned directly by the long-poll reply.
    pub location: Option<String>,
}

impl std::fmt::Debug for QrLoginResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QrLoginResult")
            .field("user_id_len", &self.user_id.len())
            .field("has_c_user_id", &self.c_user_id.is_some())
            .field("pass_token_len", &self.pass_token.len())
            .field("has_ssecurity", &self.ssecurity.is_some())
            .field("has_location", &self.location.is_some())
            .finish_non_exhaustive()
    }
}

/// Parses `callback` and `qs` from an unauthenticated `serviceLogin?sid=<sid>&_json=true` reply.
pub fn parse_qr_login_params(body: &str) -> Result<QrLoginParams, PassportError> {
    let value: serde_json::Value = serde_json::from_str(strip_prefix(body))
        .map_err(|error| PassportError::BadJson(error.to_string()))?;
    let callback = value
        .get("callback")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            PassportError::QrLogin("missing `callback` in serviceLogin reply".to_owned())
        })?;
    let qs = value
        .get("qs")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PassportError::QrLogin("missing `qs` in serviceLogin reply".to_owned()))?;
    Ok(QrLoginParams {
        callback: callback.to_owned(),
        qs: qs.to_owned(),
    })
}

/// Builds the `longPolling/loginUrl` URL from the service id and [`QrLoginParams`].
pub fn qr_login_url(
    origin: &str,
    sid: &str,
    params: &QrLoginParams,
    now_ms: u64,
) -> Result<String, PassportError> {
    let base = format!("{}/longPolling/loginUrl", origin.trim_end_matches('/'));
    let mut url = url::Url::parse(&base).map_err(|_| PassportError::BadLocation)?;
    url.query_pairs_mut()
        .append_pair("_group", "DEFAULT")
        .append_pair("_qrsize", "240")
        .append_pair("qs", &params.qs)
        .append_pair("bizDeviceType", "")
        .append_pair("callback", &params.callback)
        .append_pair("_hasLogo", "false")
        .append_pair("theme", "")
        .append_pair("_dc", &now_ms.to_string())
        .append_pair("sid", sid);
    Ok(url.into())
}

/// Parses a `longPolling/loginUrl` reply into a [`QrLoginSession`].
pub fn parse_qr_login_session(body: &str) -> Result<QrLoginSession, PassportError> {
    let value: serde_json::Value = serde_json::from_str(strip_prefix(body))
        .map_err(|error| PassportError::BadJson(error.to_string()))?;
    let code = value
        .get("code")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(-1);
    if code != 0 {
        let desc = value
            .get("desc")
            .or_else(|| value.get("description"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown error");
        return Err(PassportError::QrLogin(format!("code {code}: {desc}")));
    }
    let req = |key: &str| -> Result<String, PassportError> {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| PassportError::QrLogin(format!("missing `{key}` in loginUrl reply")))
    };
    Ok(QrLoginSession {
        login_url: req("loginUrl")?,
        qr_image_url: req("qr")?,
        lp_url: req("lp")?,
        qr_tips: value
            .get("qrTips")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        timeout_secs: value
            .get("timeout")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(300),
    })
}

/// Parses the long-poll completion body returned by `session.lp_url`.
pub fn parse_qr_login_result(body: &str) -> Result<QrLoginResult, PassportError> {
    let value: serde_json::Value = serde_json::from_str(strip_prefix(body))
        .map_err(|error| PassportError::BadJson(error.to_string()))?;
    let code = value
        .get("code")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(-1);
    if code != 0 {
        let desc = value
            .get("desc")
            .or_else(|| value.get("description"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("login not confirmed");
        return Err(PassportError::QrLogin(format!("code {code}: {desc}")));
    }
    let user_id = match value.get("userId") {
        Some(serde_json::Value::Number(n)) => n.to_string(),
        Some(serde_json::Value::String(s)) if !s.is_empty() => s.clone(),
        _ => {
            return Err(PassportError::QrLogin(
                "missing `userId` in long-poll reply".to_owned(),
            ));
        }
    };
    let pass_token = value
        .get("passToken")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            PassportError::QrLogin("missing `passToken` in long-poll reply".to_owned())
        })?;
    let c_user_id = value
        .get("cUserId")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let ssecurity = value
        .get("ssecurity")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let nonce = match value.get("nonce") {
        Some(serde_json::Value::Number(n)) => n.as_u64(),
        Some(serde_json::Value::String(s)) => s.parse::<u64>().ok(),
        _ => None,
    };
    let location = value
        .get("location")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Ok(QrLoginResult {
        user_id,
        c_user_id,
        pass_token,
        ssecurity,
        nonce,
        location,
    })
}

/// Generates a standalone Passport device id (`wb_<32 hex chars>`).
#[must_use]
pub fn generate_passport_device_id() -> String {
    use rand::Rng as _;
    use std::fmt::Write as _;

    let mut bytes = [0_u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(35);
    out.push_str("wb_");
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Starts a standalone Xiaomi Passport QR login session for `sid`.
pub fn start_qr_login(
    origin: &str,
    sid: &str,
    user_agent: &str,
) -> Result<QrLoginSession, PassportError> {
    let agent: ureq::Agent = crate::http_agent_builder(user_agent).build().into();

    let init_url = format!(
        "{}/pass/serviceLogin?sid={sid}&_json=true",
        origin.trim_end_matches('/')
    );
    let init_body = agent
        .get(&init_url)
        .call()
        .map_err(|error| PassportError::Http(error.to_string()))?
        .into_body()
        .read_to_string()
        .map_err(|error| PassportError::Http(error.to_string()))?;
    let params = parse_qr_login_params(&init_body)?;

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let url = qr_login_url(origin, sid, &params, now_ms)?;
    let qr_body = agent
        .get(&url)
        .call()
        .map_err(|error| PassportError::Http(error.to_string()))?
        .into_body()
        .read_to_string()
        .map_err(|error| PassportError::Http(error.to_string()))?;
    parse_qr_login_session(&qr_body)
}

/// Waits on `session.lp_url` until the user scans and confirms the QR code on their phone.
pub fn poll_qr_login(
    session: &QrLoginSession,
    user_agent: &str,
) -> Result<QrLoginResult, PassportError> {
    let timeout = std::time::Duration::from_secs(session.timeout_secs.clamp(30, 300) + 15);
    let agent: ureq::Agent = crate::http_agent_builder(user_agent)
        .timeout_global(Some(timeout))
        .build()
        .into();
    let body = agent
        .get(&session.lp_url)
        .call()
        .map_err(|error| PassportError::Http(error.to_string()))?
        .into_body()
        .read_to_string()
        .map_err(|error| PassportError::Http(error.to_string()))?;
    parse_qr_login_result(&body)
}

#[cfg(test)]
mod qr_tests {
    use super::*;

    #[test]
    fn parses_service_login_qr_params_and_builds_url() {
        let body = r#"&&&START&&&{"code":70016,"callback":"https://sts-idm.api.io.mi.com/sts","qs":"%3Fsid%3Dmiconnect%26_json%3Dtrue"}"#;
        let params = parse_qr_login_params(body).expect("params");
        assert_eq!(params.callback, "https://sts-idm.api.io.mi.com/sts");
        assert_eq!(params.qs, "%3Fsid%3Dmiconnect%26_json%3Dtrue");

        let url = qr_login_url(PASSPORT_ORIGIN, "miconnect", &params, 1_700_000_000_000).unwrap();
        assert!(url.starts_with("https://account.xiaomi.com/longPolling/loginUrl?"));
        assert!(url.contains("sid=miconnect"));
        assert!(url.contains("callback=https%3A%2F%2Fsts-idm.api.io.mi.com%2Fsts"));
    }

    #[test]
    fn parses_qr_login_session_and_rejects_error_codes() {
        let ok = r#"&&&START&&&{"loginUrl":"https://c3.account.xiaomi.com/longPolling/login?ticket=t1","qr":"https://account.xiaomi.com/pass/qr/login?ticket=t1","qrTips":"scan with phone","lp":"https://c3.lp.account.xiaomi.com/lp/s?k=t1","timeout":300,"code":0,"result":"ok"}"#;
        let session = parse_qr_login_session(ok).expect("session");
        assert_eq!(session.timeout_secs, 300);
        assert!(session.lp_url.contains("ticket=t1") || session.lp_url.contains("k=t1"));

        let err = r#"&&&START&&&{"code":10025,"desc":"Callback连接不合法"}"#;
        assert!(matches!(
            parse_qr_login_session(err),
            Err(PassportError::QrLogin(_))
        ));
    }

    #[test]
    fn parses_qr_login_result_with_numeric_or_string_user_id() {
        let numeric = r#"&&&START&&&{"code":0,"userId":1000000001,"cUserId":"enc-uid","passToken":"tok-abc","ssecurity":"sec-xyz","nonce":42,"location":"https://sts-idm.api.io.mi.com/sts?a=1"}"#;
        let res = parse_qr_login_result(numeric).expect("numeric result");
        assert_eq!(res.user_id, "1000000001");
        assert_eq!(res.c_user_id.as_deref(), Some("enc-uid"));
        assert_eq!(res.pass_token, "tok-abc");
        assert_eq!(res.nonce, Some(42));
        let dbg = format!("{res:?}");
        assert!(!dbg.contains("tok-abc"));

        let expired = r#"&&&START&&&{"code":70016,"desc":"timeout"}"#;
        assert!(matches!(
            parse_qr_login_result(expired),
            Err(PassportError::QrLogin(_))
        ));
    }

    #[test]
    fn generated_passport_device_id_has_expected_shape() {
        let id = generate_passport_device_id();
        assert!(id.starts_with("wb_"));
        assert_eq!(id.len(), 35);
    }
}
/// Manual diagnosis for the QR login transport chain. Run with:
///
/// ```text
/// cargo test -p mc-identity -- --ignored --nocapture qr_flow_probe
/// ```
///
/// It prints the three URLs Xiaomi hands back and what each one answers, so
/// a broken step (session creation / QR payload / long-poll) is obvious.
#[cfg(test)]
mod qr_probe_tests {
    use super::*;

    const UA: &str = "HyperConnect/1.0";

    #[test]
    #[ignore = "requires internet access to account.xiaomi.com"]
    fn qr_flow_probe() {
        let session = start_qr_login(PASSPORT_ORIGIN, crate::tokens::SID_LYRA, UA)
            .expect("Passport must issue a QR session");
        println!("login_url  = {}", session.login_url);
        println!("qr_page    = {}", session.qr_image_url);
        println!("lp_url     = {}", session.lp_url);
        println!("tips       = {}", session.qr_tips);

        // The QR payload is what the phone's account scanner consumes. A
        // browsable reply means it is a web page, not a scan target.
        let agent: ureq::Agent = crate::http_agent_builder(UA)
            .timeout_global(Some(std::time::Duration::from_secs(15)))
            .build()
            .into();
        match agent.get(&session.login_url).call() {
            Ok(response) => {
                let mime = response
                    .headers()
                    .get("content-type")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or("?")
                    .to_owned();
                let body = response.into_body().read_to_string().unwrap_or_default();
                println!("QR payload -> {mime}, {} bytes", body.len());
            }
            Err(error) => println!("QR payload -> {error}"),
        }

        // The long-poll only resolves after the phone confirms, so a timeout
        // here is the expected result for an unconfirmed session.
        let agent: ureq::Agent = crate::http_agent_builder(UA)
            .timeout_global(Some(std::time::Duration::from_secs(10)))
            .build()
            .into();
        match agent.get(&session.lp_url).call() {
            Ok(response) => {
                let body = response.into_body().read_to_string().unwrap_or_default();
                let head: String = body.chars().take(200).collect();
                println!("long-poll -> {} bytes: {head}", body.len());
            }
            Err(error) => println!("long-poll -> {error} (expected before confirmation)"),
        }
    }
}
