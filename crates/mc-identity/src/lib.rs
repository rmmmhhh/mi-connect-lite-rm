//! `lyra` device identity: standalone account credentials, device ids and the cloud channel.
//!
//! * [`account`] manages standalone Xiaomi account credentials obtained via
//!   Passport QR login (`mcl login` / `account.json` under the per-user `mcl`
//!   configuration directory: `%APPDATA%\mcl` on Windows, `~/.config/mcl`
//!   elsewhere);
//! * [`cloud_cert`] enrolls a fresh P-256 device keypair and Xiaomi-signed X.509
//!   certificate chain into `identity.json` at that same location;
//! * [`storage`] migrates credentials that old Windows builds accidentally
//!   stored relative to their working directory;
//! * [`dm`] implements the framing and messages of the cloud device-messaging
//!   channel, which is how a device joins the account and receives pushes.

pub mod account;
pub mod account_pair;
pub mod cloud_cert;
pub mod device_key;
pub mod dm;
pub mod logical_crypto;
pub mod pake;
pub mod pake_message;
pub mod passport;
pub mod socket_crypto;
pub mod storage;
pub mod tokens;
pub mod trust;
pub mod weaver;

/// Crate name, used by `mcl crates` to describe the crate inventory.
pub const CRATE: &str = "mc-identity";

/// One-line description of the responsibility this crate owns.
pub const ROLE: &str = "Manages standalone account credentials, derives the local device id, enrolls cloud certificates and drives the authentication handshake.";

/// Installs `ring` as the process-wide `rustls` crypto provider once and
/// returns a `ureq` agent config builder backed by that provider, avoiding
/// pulling in a second (`aws-lc-sys`) TLS crypto library.
pub(crate) fn http_agent_builder(
    user_agent: &str,
) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        // rustls 0.23.49 has no non-deprecated ring-only constructor (see dm::client).
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        .root_certs(ureq::tls::RootCerts::WebPki)
        .build();
    ureq::Agent::config_builder()
        .user_agent(user_agent)
        .tls_config(tls)
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn http_agent_initializes_rustls_webpki_without_panicking() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local listener");
        let port = listener.local_addr().expect("local addr").port();
        let server = thread::spawn(move || {
            let _ = listener.accept();
        });

        let agent: ureq::Agent = super::http_agent_builder("mc-identity-test")
            .timeout_global(Some(std::time::Duration::from_secs(2)))
            .build()
            .into();
        // Hits the TLS handshake path (which materializes `RootCerts::WebPki`)
        // against a loopback socket that drops immediately — must return an
        // Err rather than panicking on disabled WebPki roots.
        let result = agent.get(format!("https://127.0.0.1:{port}/")).call();
        assert!(result.is_err());
        let _ = server.join();
    }
}
