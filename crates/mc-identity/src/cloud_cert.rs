//! Xiaomi cloud X.509 certificate enrollment for same-account Lyra trust.
//!
//! Same-account mutual recognition (`trust_level = 10`) relies on a Xiaomi-signed
//! certificate chain rather than borrowing the official app's App-Group Keychain
//! private key:
//!
//! 1. Generate our own fresh P-256 [`DeviceKey`] and 6-byte [`DidLong`].
//! 2. Fetch the account's intermediate CA certificate (`Cert2`) from
//!    `/appgateway/miot/miconnect_server/MiconnectService/common/lv2Cert`.
//! 3. Build a PKCS#10 CSR with subject
//!    `CN=lyra.<b64url(SHA256(did_long + user_id))>.<did_long>.<platform type>` and submit it to
//!    `/appgateway/miot/miconnect_server/MiconnectService/common/lyra/getCert` to
//!    obtain our Xiaomi-signed leaf certificate (`Cert3`).
//! 4. Persist the keypair, `DidLong`, `Cert2`, and `Cert3` under
//!    `identity.json` under the per-user `mcl` configuration directory with
//!    `0600` permissions on Unix.
//!
//! Both RPC endpoints use the `MIOT-ENCRYPT-ALGORITHM: ENCRYPT-AES` +
//! `SHA-ALGORITHM: HASH-SHA256` wire format:
//!
//! * `_nonce = base64(rand(8) || be_u32(unix_seconds / 60))`
//! * `key = SHA-256(base64_decode(ssecurity) || raw_nonce_12b)`
//! * `signed_nonce = base64(key)`
//! * `data = base64(AES-256-GCM(key, rand_nonce_12b, "", json))` where ciphertext is
//!   `gcm_nonce(12) || ciphertext || tag(16)`
//! * `rc4_hash__ = 10 random ASCII alphanumeric characters`
//! * `signature = base64(SHA-256("POST&<path>&data=<data>&rc4_hash__=<rc4_hash__>&<signed_nonce>"))`
//! * Response body is base64-encoded `gcm_nonce(12) || ciphertext || tag(16)` under the
//!   same `key`.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD};
use mc_proto::did::{DidLong, DidShort};
use mc_proto::discovery::TYPE_COMPUTER;
use rand::Rng as _;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use sha2::{Digest as _, Sha256};

use crate::account::{AccountMaterial, StoredAccount, uid_hash_hex};
use crate::device_key::DeviceKey;
use crate::passport::{self, AccountCookies, PASSPORT_ORIGIN};
use crate::tokens::SID_LYRA;

/// Default China-region Xiaomi Lyra cloud API origin.
pub const DEFAULT_CLOUD_ORIGIN: &str = "https://idm.api.io.mi.com/app";

/// Cloud RPC path returning the intermediate CA certificate (`Cert2`).
pub const PATH_CERT2: &str = "/appgateway/miot/miconnect_server/MiconnectService/common/lv2Cert";

/// Cloud RPC path issuing the device leaf certificate (`Cert3`) for a CSR.
pub const PATH_CERT3: &str =
    "/appgateway/miot/miconnect_server/MiconnectService/common/lyra/getCert";

/// `User-Agent` header expected by the cloud RPC endpoint.
const CLOUD_USER_AGENT: &str = "IDM";

/// `User-Agent` header used when refreshing a `miconnect` service token via Passport.
const PASSPORT_USER_AGENT: &str = "HyperConnect/1.0";

const RC4_ALPHABET: &[u8; 62] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// Errors returned while generating CSRs, calling the cloud CA, or loading local bundles.
#[derive(Debug, thiserror::Error)]
pub enum CloudCertError {
    /// Failed to sign or parse the local P-256 keypair.
    #[error("device key error: {0}")]
    Key(String),
    /// Invalid base64 or secret length for `ssecurity`.
    #[error("invalid ssecurity material: {0}")]
    BadSecret(String),
    /// AES-256-GCM encryption or decryption failed.
    #[error("cloud RPC crypto failure: {0}")]
    Crypto(String),
    /// HTTP transport error calling Xiaomi's cloud endpoint.
    #[error("cloud HTTP error: {0}")]
    Http(String),
    /// Cloud endpoint returned invalid JSON or a non-zero business status code.
    #[error("cloud API error (code {code}): {message}")]
    Api {
        /// Business status code from the JSON envelope.
        code: i64,
        /// Server-supplied message.
        message: String,
    },
    /// Cloud response JSON was missing an expected field or malformed.
    #[error("unexpected cloud response: {0}")]
    MalformedResponse(String),
    /// PEM encoding or decoding failed.
    #[error("invalid PEM certificate: {0}")]
    Pem(String),
    /// Failed to read or write the local identity bundle file.
    #[error("identity bundle I/O at {path}: {source}")]
    Io {
        /// File path involved.
        path: PathBuf,
        /// Underlying OS error.
        source: std::io::Error,
    },
    /// Required account or service-token credentials are missing.
    #[error("missing credentials: {0}")]
    Credentials(String),
}

/// One encrypted and signed `MIoT` cloud RPC request ready to POST as form data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedMiotRequest {
    /// Standard base64-encoded 12-byte `_nonce`.
    pub nonce: String,
    /// Standard base64-encoded AES-256-GCM encrypted JSON payload.
    pub data: String,
    /// 10-character random alphanumeric salt (`rc4_hash__`).
    pub rc4_hash: String,
    /// Standard base64-encoded SHA-256 request signature.
    pub signature: String,
    /// Derived 32-byte AES-256-GCM key used to decrypt the server's reply.
    pub response_key: [u8; 32],
}

impl EncryptedMiotRequest {
    /// Encodes the four form fields as `application/x-www-form-urlencoded`.
    #[must_use]
    pub fn form_body(&self) -> String {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        serializer
            .append_pair("_nonce", &self.nonce)
            .append_pair("data", &self.data)
            .append_pair("rc4_hash__", &self.rc4_hash)
            .append_pair("signature", &self.signature);
        serializer.finish()
    }
}

/// Service-token session required to authenticate with `idm.api.io.mi.com`.
#[derive(Clone, PartialEq, Eq)]
pub struct CloudSession {
    /// Numeric Xiaomi account id.
    pub user_id: String,
    /// Encrypted user id (`cUserId`) sent in the `Cookie` header.
    pub c_user_id: String,
    /// `miconnect` service token sent in the `Cookie` header.
    pub service_token: String,
    /// Base64-encoded `ssecurity` shared secret for `miconnect`.
    pub ssecurity: String,
}

impl std::fmt::Debug for CloudSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudSession")
            .field("user_id_len", &self.user_id.len())
            .field("c_user_id_len", &self.c_user_id.len())
            .field("service_token_len", &self.service_token.len())
            .field("ssecurity_len", &self.ssecurity.len())
            .finish()
    }
}

impl CloudSession {
    /// Loads a `miconnect` cloud session using standalone credentials saved by `mcl login`.
    pub fn from_stored_account(path: &Path) -> Result<Self, CloudCertError> {
        let stored = StoredAccount::load(path)
            .map_err(|error| CloudCertError::Credentials(error.to_string()))?;
        Self::mint_from_account(&stored.into_material())
    }

    /// Mints a fresh `miconnect` service token using `AccountMaterial::pass_token`.
    pub fn mint_from_account(account: &AccountMaterial) -> Result<Self, CloudCertError> {
        let cookies = AccountCookies {
            user_id: account.user_id.clone(),
            c_user_id: account.c_user_id.clone().unwrap_or_default(),
            pass_token: account.pass_token.clone(),
            device_id: account.device_id.clone(),
        };
        let minted =
            passport::fetch_service_token(PASSPORT_ORIGIN, SID_LYRA, &cookies, PASSPORT_USER_AGENT)
                .map_err(|error| CloudCertError::Credentials(error.to_string()))?;
        let c_user_id = minted
            .c_user_id
            .or_else(|| account.c_user_id.clone())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                CloudCertError::Credentials(
                    "passport exchange returned neither cached nor fresh cUserId".to_owned(),
                )
            })?;
        Ok(Self {
            user_id: account.user_id.clone(),
            c_user_id,
            service_token: minted.token,
            ssecurity: minted.ssecurity,
        })
    }
}

/// Locally persisted Xiaomi-signed Lyra identity bundle (`identity.json` under
/// the per-user `mcl` configuration directory).
#[derive(Clone, PartialEq, Eq)]
pub struct IdentityCertBundle {
    /// Numeric Xiaomi account id.
    pub user_id: String,
    /// Uppercase 4-hex-char `uid_hash` (`SHA-256(user_id)[0..2]`).
    pub uid_hash_hex: String,
    /// 8-char base64url `DidLong` (6 raw bytes).
    pub did_long: String,
    /// 8-char uppercase hex `DidShort` (first 4 bytes of `did_long`).
    pub did_short: String,
    /// Device unique identifier (`uniDid`) submitted during enrollment.
    pub uni_did: String,
    /// Device type enrolled in the certificate (`14` `MacBook`, `21` `OtherPc` on Windows).
    pub device_type: u32,
    /// Lowercase hex P-256 private scalar (32 bytes = 64 hex chars).
    pub private_key_hex: String,
    /// Xiaomi intermediate CA certificate (`Cert2`) in PEM format.
    pub cert2_pem: String,
    /// Xiaomi-signed device leaf certificate (`Cert3`) in PEM format.
    pub cert3_pem: String,
    /// Unix timestamp (seconds) when the bundle was enrolled.
    pub enrolled_at_unix: u64,
}

impl std::fmt::Debug for IdentityCertBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityCertBundle")
            .field("uid_hash_hex", &self.uid_hash_hex)
            .field("did_long", &self.did_long)
            .field("did_short", &self.did_short)
            .field("device_type", &self.device_type)
            .field("cert2_pem_len", &self.cert2_pem.len())
            .field("cert3_pem_len", &self.cert3_pem.len())
            .field("enrolled_at_unix", &self.enrolled_at_unix)
            .finish_non_exhaustive()
    }
}

impl IdentityCertBundle {
    /// Default storage location: `identity.json` under the per-user `mcl`
    /// configuration directory (`%APPDATA%\mcl` on Windows, `~/.config/mcl`
    /// elsewhere). It never depends on the process working directory.
    #[must_use]
    pub fn default_path() -> PathBuf {
        mc_core::paths::config_dir().join("identity.json")
    }

    /// Loads an existing identity bundle from `path`.
    pub fn load(path: &Path) -> Result<Self, CloudCertError> {
        let text = std::fs::read_to_string(path).map_err(|source| CloudCertError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| CloudCertError::MalformedResponse(error.to_string()))?;
        let str_field = |key: &str| -> Result<String, CloudCertError> {
            value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| {
                    CloudCertError::MalformedResponse(format!("identity bundle missing `{key}`"))
                })
        };
        let device_type = value
            .get("device_type")
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(u32::from(TYPE_COMPUTER));
        let enrolled_at_unix = value
            .get("enrolled_at_unix")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        Ok(Self {
            user_id: str_field("user_id")?,
            uid_hash_hex: str_field("uid_hash_hex")?,
            did_long: str_field("did_long")?,
            did_short: str_field("did_short")?,
            uni_did: str_field("uni_did")?,
            device_type,
            private_key_hex: str_field("private_key_hex")?,
            cert2_pem: str_field("cert2_pem")?,
            cert3_pem: str_field("cert3_pem")?,
            enrolled_at_unix,
        })
    }

    /// Persists the identity bundle to `path` with owner-only (`0600`) permissions.
    pub fn save(&self, path: &Path) -> Result<(), CloudCertError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| CloudCertError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let body = serde_json::json!({
            "user_id": self.user_id,
            "uid_hash_hex": self.uid_hash_hex,
            "did_long": self.did_long,
            "did_short": self.did_short,
            "uni_did": self.uni_did,
            "device_type": self.device_type,
            "private_key_hex": self.private_key_hex,
            "cert2_pem": self.cert2_pem,
            "cert3_pem": self.cert3_pem,
            "enrolled_at_unix": self.enrolled_at_unix,
        });
        let rendered = serde_json::to_string_pretty(&body)
            .map_err(|error| CloudCertError::MalformedResponse(error.to_string()))?;
        let io_error = |source| CloudCertError::Io {
            path: path.to_path_buf(),
            source,
        };
        std::fs::write(path, rendered).map_err(io_error)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .map_err(io_error)?;
        }
        Ok(())
    }

    /// Reconstructs the P-256 [`DeviceKey`] bound to `cert3_pem`.
    pub fn device_key(&self) -> Result<DeviceKey, CloudCertError> {
        let bytes = decode_hex(&self.private_key_hex)
            .ok_or_else(|| CloudCertError::Key("private_key_hex is not valid hex".to_owned()))?;
        DeviceKey::from_scalar(&bytes).map_err(|error| CloudCertError::Key(error.to_string()))
    }

    /// Parses the stored `did_short`.
    pub fn parsed_did_short(&self) -> Result<DidShort, CloudCertError> {
        DidShort::parse(&self.did_short)
            .map_err(|error| CloudCertError::MalformedResponse(error.to_string()))
    }

    /// Decodes `cert2_pem` into raw X.509 DER bytes.
    pub fn cert2_der(&self) -> Result<Vec<u8>, CloudCertError> {
        pem_to_der(&self.cert2_pem, "CERTIFICATE")
    }

    /// Decodes `cert3_pem` into raw X.509 DER bytes.
    pub fn cert3_der(&self) -> Result<Vec<u8>, CloudCertError> {
        pem_to_der(&self.cert3_pem, "CERTIFICATE")
    }

    /// Returns the two-byte `uid_hash` decoded from `uid_hash_hex`.
    #[must_use]
    pub fn uid_hash_bytes(&self) -> [u8; 2] {
        crate::account::uid_hash(&self.user_id)
    }
}

/// Computes the exact CSR `CN` value (`lyra.<uid_did_hash>.<did_long>.<device_type>`).
#[must_use]
pub fn cert3_subject_cn(did: &DidLong, user_id: &str, device_type: u32) -> String {
    let did_b64 = did.to_text();
    let mut hash_input = String::with_capacity(did_b64.len() + user_id.len());
    hash_input.push_str(&did_b64);
    hash_input.push_str(user_id);
    let digest = Sha256::digest(hash_input.as_bytes());
    let uid_did_hash = URL_SAFE_NO_PAD.encode(digest);
    format!("lyra.{uid_did_hash}.{did_b64}.{device_type}")
}

/// Builds a PEM-encoded PKCS#10 CSR signed with `key` (ECDSA-P256-SHA256) for `CN=<cn>`.
pub fn build_ecdsa_p256_csr_pem(key: &DeviceKey, cn: &str) -> Result<String, CloudCertError> {
    let der = build_ecdsa_p256_csr_der(key, cn)?;
    Ok(der_to_pem(&der, "CERTIFICATE REQUEST"))
}

/// Builds a DER-encoded PKCS#10 CSR signed with `key` (ECDSA-P256-SHA256) for `CN=<cn>`.
pub fn build_ecdsa_p256_csr_der(key: &DeviceKey, cn: &str) -> Result<Vec<u8>, CloudCertError> {
    // OID 2.5.4.3 (id-at-commonName)
    let oid_cn = der_tlv(0x06, &[0x55, 0x04, 0x03]);
    let cn_utf8 = der_tlv(0x0c, cn.as_bytes());
    let atv = der_tlv(0x30, &[oid_cn, cn_utf8].concat());
    let rdn = der_tlv(0x31, &atv);
    let subject = der_tlv(0x30, &rdn);

    // OID 1.2.840.10045.2.1 (id-ecPublicKey) + OID 1.2.840.10045.3.1.7 (prime256v1)
    let oid_ec_pubkey = der_tlv(0x06, &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]);
    let oid_prime256v1 = der_tlv(0x06, &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]);
    let pubkey_alg = der_tlv(0x30, &[oid_ec_pubkey, oid_prime256v1].concat());
    let mut pubkey_bits = Vec::with_capacity(66);
    pubkey_bits.push(0x00);
    pubkey_bits.extend_from_slice(&key.public_point());
    let subject_pk_info = der_tlv(0x30, &[pubkey_alg, der_tlv(0x03, &pubkey_bits)].concat());

    // CertificationRequestInfo ::= SEQUENCE { version INTEGER 0, subject, subjectPKInfo, [0] attributes }
    let version = der_tlv(0x02, &[0x00]);
    let attributes = der_tlv(0xa0, &[]);
    let cri = der_tlv(
        0x30,
        &[version, subject, subject_pk_info, attributes].concat(),
    );

    let sig_der = key
        .sign_ecdsa_sha256_der(&cri)
        .map_err(|error| CloudCertError::Key(error.to_string()))?;

    // OID 1.2.840.10045.4.3.2 (ecdsa-with-SHA256)
    let oid_ecdsa_sha256 = der_tlv(0x06, &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]);
    let sig_alg = der_tlv(0x30, &oid_ecdsa_sha256);
    let mut sig_bits = Vec::with_capacity(1 + sig_der.len());
    sig_bits.push(0x00);
    sig_bits.extend_from_slice(&sig_der);

    Ok(der_tlv(
        0x30,
        &[cri, sig_alg, der_tlv(0x03, &sig_bits)].concat(),
    ))
}

/// Encrypts and signs one `MIoT` `ENCRYPT-AES` + `HASH-SHA256` RPC request.
pub fn miot_encrypt_request(
    path: &str,
    body_json: &str,
    ssecurity: &str,
    nonce_raw: [u8; 12],
    gcm_nonce: [u8; 12],
    rc4_hash: String,
) -> Result<EncryptedMiotRequest, CloudCertError> {
    let ssecurity_raw = BASE64
        .decode(ssecurity.trim())
        .map_err(|error| CloudCertError::BadSecret(error.to_string()))?;
    if ssecurity_raw.is_empty() {
        return Err(CloudCertError::BadSecret("empty ssecurity".to_owned()));
    }

    let mut key_input = Vec::with_capacity(ssecurity_raw.len() + nonce_raw.len());
    key_input.extend_from_slice(&ssecurity_raw);
    key_input.extend_from_slice(&nonce_raw);
    let key_digest = Sha256::digest(&key_input);
    let mut response_key = [0_u8; 32];
    response_key.copy_from_slice(&key_digest);

    let nonce_b64 = BASE64.encode(nonce_raw);
    let signed_nonce = BASE64.encode(response_key);

    let encrypted_bytes = aes_256_gcm_encrypt(&response_key, gcm_nonce, body_json.as_bytes())?;
    let data_b64 = BASE64.encode(encrypted_bytes);

    let sig_input = format!("POST&{path}&data={data_b64}&rc4_hash__={rc4_hash}&{signed_nonce}");
    let signature = BASE64.encode(Sha256::digest(sig_input.as_bytes()));

    Ok(EncryptedMiotRequest {
        nonce: nonce_b64,
        data: data_b64,
        rc4_hash,
        signature,
        response_key,
    })
}

/// Decrypts a base64-encoded AES-256-GCM cloud response body.
pub fn miot_decrypt_response(
    response_b64: &str,
    response_key: &[u8; 32],
) -> Result<String, CloudCertError> {
    let raw = BASE64
        .decode(response_b64.trim())
        .map_err(|error| CloudCertError::Crypto(format!("response base64: {error}")))?;
    let plain = aes_256_gcm_decrypt(response_key, &raw)?;
    String::from_utf8(plain)
        .map_err(|error| CloudCertError::MalformedResponse(format!("response utf8: {error}")))
}

/// Executes one encrypted `MIoT` RPC POST request and returns the parsed JSON body.
pub fn post_miot_json(
    origin: &str,
    path: &str,
    payload: &serde_json::Value,
    session: &CloudSession,
) -> Result<serde_json::Value, CloudCertError> {
    let body_json = serde_json::to_string(payload)
        .map_err(|error| CloudCertError::MalformedResponse(error.to_string()))?;

    let nonce_raw = generate_miot_nonce();
    let mut gcm_nonce = [0_u8; 12];
    rand::rng().fill_bytes(&mut gcm_nonce);
    let rc4_hash = generate_rc4_hash();

    let encrypted = miot_encrypt_request(
        path,
        &body_json,
        &session.ssecurity,
        nonce_raw,
        gcm_nonce,
        rc4_hash,
    )?;

    let url = format!("{}{}", origin.trim_end_matches('/'), path);
    let cookie = format!(
        "serviceToken={}; cUserId={}",
        session.service_token, session.c_user_id
    );

    let agent: ureq::Agent = crate::http_agent_builder(CLOUD_USER_AGENT)
        .http_status_as_error(false)
        .build()
        .into();

    let response = agent
        .post(&url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("X-XIAOMI-PROTOCAL-FLAG", "PROTOCAL-HTTPS")
        .header("MIOT-ENCRYPT-ALGORITHM", "ENCRYPT-AES")
        .header("SHA-ALGORITHM", "HASH-SHA256")
        .header("Cookie", &cookie)
        .send(encrypted.form_body())
        .map_err(|error| CloudCertError::Http(error.to_string()))?;

    let status = response.status().as_u16();
    let raw_body = response
        .into_body()
        .read_to_string()
        .map_err(|error| CloudCertError::Http(error.to_string()))?;
    if status != 200 {
        return Err(CloudCertError::Http(format!(
            "HTTP {status} from {path}: {}",
            raw_body.chars().take(200).collect::<String>()
        )));
    }

    let decrypted = miot_decrypt_response(&raw_body, &encrypted.response_key)?;
    let parsed: serde_json::Value = serde_json::from_str(&decrypted)
        .map_err(|error| CloudCertError::MalformedResponse(format!("JSON: {error}")))?;
    let code = parsed
        .get("code")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(-1);
    if code != 0 {
        let message = parsed
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown error")
            .to_owned();
        return Err(CloudCertError::Api { code, message });
    }
    Ok(parsed)
}

/// Fetches the Xiaomi intermediate CA certificate (`Cert2`) in PEM format.
pub fn fetch_cert2(origin: &str, session: &CloudSession) -> Result<String, CloudCertError> {
    let reply = post_miot_json(origin, PATH_CERT2, &serde_json::json!({}), session)?;
    extract_cert_pem(&reply, "lv2Cert")
}

/// Requests a Xiaomi-signed device leaf certificate (`Cert3`) for `did` and `key`.
pub fn fetch_cert3(
    origin: &str,
    session: &CloudSession,
    did: &DidLong,
    device_type: u32,
    uni_did: &str,
    key: &DeviceKey,
) -> Result<String, CloudCertError> {
    let cn = cert3_subject_cn(did, &session.user_id, device_type);
    let csr_pem = build_ecdsa_p256_csr_pem(key, &cn)?;
    let payload = serde_json::json!({
        "did": did.to_text(),
        "deviceType": device_type,
        "csr": csr_pem,
        "uniDid": uni_did,
        "preDid": "",
        "preUid": 0,
    });
    let reply = post_miot_json(origin, PATH_CERT3, &payload, session)?;
    let cert3_pem = extract_cert_pem(&reply, "lyra/getCert")?;
    let issued_type = cert3_pem_device_type(&cert3_pem)?;
    if issued_type != device_type {
        return Err(CloudCertError::MalformedResponse(format!(
            "Cert3 CN device type {issued_type} does not match requested {device_type}"
        )));
    }
    Ok(cert3_pem)
}

/// Reads the trailing device-type component from a `lyra.<hash>.<did>.<type>[.<flag>]` CN.
fn cert3_cn_device_type(common_name: &str) -> Option<u32> {
    let mut parts = common_name.split('.');
    if parts.next()? != "lyra" {
        return None;
    }
    let _uid_did_hash = parts.next()?;
    let _did = parts.next()?;
    parts.next()?.parse().ok()
}

/// Extracts and validates the device type embedded in a signed `Cert3`'s subject CN.
fn cert3_pem_device_type(cert3_pem: &str) -> Result<u32, CloudCertError> {
    let parsed = crate::account_pair::extract_cert_cn_and_p256_pubkey(cert3_pem.as_bytes())
        .map_err(|error| CloudCertError::MalformedResponse(error.to_string()))?;
    cert3_cn_device_type(&parsed.common_name).ok_or_else(|| {
        CloudCertError::MalformedResponse(format!(
            "unexpected Cert3 subject CN `{}`",
            parsed.common_name
        ))
    })
}

/// Enrolls a fresh P-256 keypair + `DidLong` with Xiaomi's cloud CA using the
/// active platform/selected `lyraDeviceType` and returns an
/// [`IdentityCertBundle`] ready for persistence and `AccountPairHandshake`.
pub fn enroll_device_certs(
    origin: &str,
    session: &CloudSession,
) -> Result<IdentityCertBundle, CloudCertError> {
    enroll_device_certs_with_type(
        origin,
        session,
        u32::from(mc_proto::platform::lyra_device_type()),
    )
}

/// Enrolls a fresh P-256 keypair + `DidLong` with Xiaomi's cloud CA for an
/// explicit `device_type` (for example `4` Xiaomi PC, `21` Other PC, or
/// `13..=17` Mac models) and returns an [`IdentityCertBundle`].
pub fn enroll_device_certs_with_type(
    origin: &str,
    session: &CloudSession,
    device_type: u32,
) -> Result<IdentityCertBundle, CloudCertError> {
    let key = DeviceKey::generate();
    let did = generate_did_long();
    let uni_did = generate_uni_did();
    let device_type = u32::from(u8::try_from(device_type).map_or_else(
        |_| mc_proto::platform::default_lyra_device_type(),
        mc_proto::platform::normalize_lyra_device_type,
    ));

    let cert2_pem = fetch_cert2(origin, session)?;
    let cert3_pem = fetch_cert3(origin, session, &did, device_type, &uni_did, &key)?;

    // Validate both PEM blocks decode cleanly to DER before returning.
    let _ = pem_to_der(&cert2_pem, "CERTIFICATE")?;
    let _ = pem_to_der(&cert3_pem, "CERTIFICATE")?;

    let enrolled_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    Ok(IdentityCertBundle {
        user_id: session.user_id.clone(),
        uid_hash_hex: uid_hash_hex(&session.user_id),
        did_long: did.to_text(),
        did_short: did.short().to_text(),
        uni_did,
        device_type,
        private_key_hex: encode_hex(&key.scalar()),
        cert2_pem,
        cert3_pem,
        enrolled_at_unix,
    })
}

/// Decodes a single PEM block with the expected `label` into raw DER bytes.
pub fn pem_to_der(pem: &str, label: &str) -> Result<Vec<u8>, CloudCertError> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = pem
        .find(&begin)
        .ok_or_else(|| CloudCertError::Pem(format!("missing `{begin}`")))?
        + begin.len();
    let finish = pem[start..]
        .find(&end)
        .ok_or_else(|| CloudCertError::Pem(format!("missing `{end}`")))?;
    let body: String = pem[start..start + finish]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    BASE64
        .decode(body)
        .map_err(|error| CloudCertError::Pem(error.to_string()))
}

/// Encodes DER bytes into a standard 64-column PEM block.
#[must_use]
pub fn der_to_pem(der: &[u8], label: &str) -> String {
    let encoded = BASE64.encode(der);
    let mut out = String::with_capacity(encoded.len() + 80);
    out.push_str("-----BEGIN ");
    out.push_str(label);
    out.push_str("-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        if let Ok(line) = std::str::from_utf8(chunk) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("-----END ");
    out.push_str(label);
    out.push_str("-----\n");
    out
}

fn extract_cert_pem(reply: &serde_json::Value, endpoint: &str) -> Result<String, CloudCertError> {
    reply
        .get("result")
        .and_then(|result| result.get("cert"))
        .and_then(serde_json::Value::as_str)
        .filter(|cert| !cert.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            CloudCertError::MalformedResponse(format!("{endpoint} reply missing `result.cert`"))
        })
}

fn generate_miot_nonce() -> [u8; 12] {
    let mut nonce = [0_u8; 12];
    rand::rng().fill_bytes(&mut nonce[..8]);
    let minutes = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 60);
    let minutes_u32 = u32::try_from(minutes).unwrap_or(u32::MAX);
    nonce[8..12].copy_from_slice(&minutes_u32.to_be_bytes());
    nonce
}

fn generate_rc4_hash() -> String {
    let mut raw = [0_u8; 10];
    rand::rng().fill_bytes(&mut raw);
    raw.iter()
        .map(|byte| RC4_ALPHABET[usize::from(*byte) % RC4_ALPHABET.len()] as char)
        .collect()
}

fn generate_did_long() -> DidLong {
    let mut bytes = [0_u8; 6];
    rand::rng().fill_bytes(&mut bytes);
    if bytes[..4] == [0, 0, 0, 0] {
        bytes[0] = 0x4d;
    }
    DidLong::from_bytes(bytes)
}

fn generate_uni_did() -> String {
    let mut bytes = [0_u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

fn aes_256_gcm_encrypt(
    key_bytes: &[u8; 32],
    nonce_bytes: [u8; 12],
    plaintext: &[u8],
) -> Result<Vec<u8>, CloudCertError> {
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| CloudCertError::Crypto("invalid AES-256-GCM key".to_owned()))?;
    let key = LessSafeKey::new(unbound);
    let mut in_out = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::empty(),
        &mut in_out,
    )
    .map_err(|_| CloudCertError::Crypto("AES-256-GCM seal failed".to_owned()))?;
    let mut out = Vec::with_capacity(12 + in_out.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&in_out);
    Ok(out)
}

fn aes_256_gcm_decrypt(key_bytes: &[u8; 32], data: &[u8]) -> Result<Vec<u8>, CloudCertError> {
    if data.len() < 28 {
        return Err(CloudCertError::Crypto(format!(
            "AES-256-GCM payload too short ({} bytes)",
            data.len()
        )));
    }
    let mut nonce_bytes = [0_u8; 12];
    nonce_bytes.copy_from_slice(&data[..12]);
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| CloudCertError::Crypto("invalid AES-256-GCM key".to_owned()))?;
    let key = LessSafeKey::new(unbound);
    let mut in_out = data[12..].to_vec();
    let plain = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::empty(),
            &mut in_out,
        )
        .map_err(|_| CloudCertError::Crypto("AES-256-GCM authentication failed".to_owned()))?;
    Ok(plain.to_vec())
}

fn der_tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 5 + value.len());
    out.push(tag);
    let len = value.len();
    if len < 0x80 {
        out.push(u8::try_from(len).unwrap_or(0));
    } else if len <= 0xff {
        out.push(0x81);
        out.push(u8::try_from(len).unwrap_or(0));
    } else if len <= 0xffff {
        out.push(0x82);
        let bytes = u16::try_from(len).unwrap_or(0).to_be_bytes();
        out.extend_from_slice(&bytes);
    } else {
        out.push(0x84);
        let bytes = u32::try_from(len).unwrap_or(0).to_be_bytes();
        out.extend_from_slice(&bytes);
    }
    out.extend_from_slice(value);
    out
}

fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if text.is_empty()
        || !text.len().is_multiple_of(2)
        || !text.chars().all(|c| c.is_ascii_hexdigit())
    {
        return None;
    }
    Some(
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap_or(0))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cert3_cn_matches_expected_format() {
        let did = DidLong::parse("Gis8TVpr").expect("valid did");
        let cn = cert3_subject_cn(&did, "2400000000", 14);
        let parts: Vec<&str> = cn.split('.').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], "lyra");
        assert_eq!(parts[1].len(), 43);
        assert_eq!(parts[2], "Gis8TVpr");
        assert_eq!(parts[3], "14");
        assert!(!parts[1].contains('='));
    }

    #[test]
    fn cert3_cn_device_type_reads_the_requested_type() {
        let did = DidLong::parse("Gis8TVpr").expect("valid did");
        for device_type in [14, 21] {
            let cn = cert3_subject_cn(&did, "2400000000", device_type);
            assert_eq!(cert3_cn_device_type(&cn), Some(device_type));
        }
        assert_eq!(
            cert3_cn_device_type("lyra.hash.did.21.flag"),
            Some(21),
            "an optional trailing CN field must not hide the device type"
        );
        assert_eq!(cert3_cn_device_type("not-a-lyra-cn"), None);
    }

    #[test]
    fn pkcs10_csr_der_has_valid_structure_and_signature() {
        let key = DeviceKey::generate();
        let did = DidLong::parse("Gis8TVpr").expect("valid did");
        let cn = cert3_subject_cn(&did, "2400000000", 14);
        let pem = build_ecdsa_p256_csr_pem(&key, &cn).expect("csr pem");
        assert!(pem.starts_with("-----BEGIN CERTIFICATE REQUEST-----\n"));
        assert!(pem.ends_with("-----END CERTIFICATE REQUEST-----\n"));

        let der = pem_to_der(&pem, "CERTIFICATE REQUEST").expect("csr der");
        // Outer SEQUENCE
        assert_eq!(der[0], 0x30);
        // Must contain the CN string verbatim inside UTF8String
        assert!(
            der.windows(cn.len()).any(|w| w == cn.as_bytes()),
            "CSR DER should contain CN={cn}"
        );
        // Must contain the uncompressed 65-byte public key point
        let pub_point = key.public_point();
        assert!(
            der.windows(pub_point.len()).any(|w| w == pub_point),
            "CSR DER should embed P-256 uncompressed public point"
        );
    }

    #[test]
    fn miot_aes_gcm_request_and_response_round_trip() {
        let ssecurity = BASE64.encode([0x11_u8; 16]);
        let nonce_raw = [1, 2, 3, 4, 5, 6, 7, 8, 0x01, 0xc3, 0x50, 0x00];
        let gcm_nonce = [0xaa_u8; 12];
        let req = miot_encrypt_request(
            PATH_CERT2,
            "{}",
            &ssecurity,
            nonce_raw,
            gcm_nonce,
            "AbCdEf1234".to_owned(),
        )
        .expect("encrypts");

        // Request ciphertext decrypts back to "{}" with response_key
        let plain = miot_decrypt_response(&req.data, &req.response_key).expect("decrypts");
        assert_eq!(plain, "{}");

        // Signature matches SHA-256 of canonical string
        let signed_nonce = BASE64.encode(req.response_key);
        let expected_sig = BASE64.encode(Sha256::digest(
            format!(
                "POST&{PATH_CERT2}&data={}&rc4_hash__=AbCdEf1234&{signed_nonce}",
                req.data
            )
            .as_bytes(),
        ));
        assert_eq!(req.signature, expected_sig);

        // Form body contains all four required fields
        let form = req.form_body();
        assert!(form.contains("_nonce="));
        assert!(form.contains("&data="));
        assert!(form.contains("&rc4_hash__=AbCdEf1234"));
        assert!(form.contains("&signature="));
    }

    #[test]
    fn identity_bundle_round_trips_on_disk() {
        let key = DeviceKey::generate();
        let did = DidLong::parse("Dx4tPFpr").expect("valid did");
        let bundle = IdentityCertBundle {
            user_id: "2400000000".to_owned(),
            uid_hash_hex: uid_hash_hex("2400000000"),
            did_long: did.to_text(),
            did_short: did.short().to_text(),
            uni_did: "00000000-0000-4000-8000-000000000001".to_owned(),
            device_type: 14,
            private_key_hex: encode_hex(&key.scalar()),
            cert2_pem: der_to_pem(&[0x30, 0x03, 0x02, 0x01, 0x01], "CERTIFICATE"),
            cert3_pem: der_to_pem(&[0x30, 0x03, 0x02, 0x01, 0x02], "CERTIFICATE"),
            enrolled_at_unix: 1_700_000_000,
        };
        let path = std::env::temp_dir().join(format!(
            "mcl-identity-bundle-test-{}.json",
            std::process::id()
        ));
        bundle.save(&path).expect("saves");
        let loaded = IdentityCertBundle::load(&path).expect("loads");
        let _ = std::fs::remove_file(&path);
        assert_eq!(loaded, bundle);
        assert_eq!(
            loaded.device_key().expect("key").public_point(),
            key.public_point()
        );
        assert_eq!(
            loaded.cert2_der().expect("cert2"),
            vec![0x30, 0x03, 0x02, 0x01, 0x01]
        );
        assert_eq!(
            loaded.cert3_der().expect("cert3"),
            vec![0x30, 0x03, 0x02, 0x01, 0x02]
        );
    }
}
