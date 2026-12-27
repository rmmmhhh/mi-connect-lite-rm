//! GitHub release update check for the Windows shell.
//!
//! Parsing, URL validation, version comparison, and HTTP status mapping live in
//! [`mc_core::update`] so Windows and macOS stay identical.

use std::time::Duration;

pub use mc_core::update::{ReleaseInfo, is_newer};

/// Fetches the latest GitHub release on a background thread.
pub fn fetch_latest() -> Result<ReleaseInfo, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(concat!("MiConnectLite/", env!("CARGO_PKG_VERSION")))
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into();
    let response = agent
        .get(mc_core::update::LATEST_RELEASE_API_URL)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|error| format!("网络请求失败：{error}"))?;
    let status = response.status().as_u16();
    let body = response
        .into_body()
        .read_to_string()
        .map_err(|error| format!("读取响应失败：{error}"))?;
    if status != 200 {
        return Err(mc_core::update::http_status_error(status));
    }
    mc_core::update::parse_release_json(&body)
}

#[cfg(test)]
mod tests {
    use super::{ReleaseInfo, is_newer};
    use mc_core::update::parse_release_json;

    #[test]
    fn compares_dotted_versions_and_ignores_v_prefix() {
        assert!(is_newer("v0.3.0", "0.2.0"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.2.1"));
        assert!(!is_newer("v0.2.0-rc.1", "0.2.0"));
    }

    #[test]
    fn parses_release_json_and_rejects_unsafe_links() {
        let release = parse_release_json(
            r#"{"tag_name":"v0.3.0","html_url":"https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/v0.3.0"}"#,
        )
        .expect("release");
        assert_eq!(
            release,
            ReleaseInfo {
                tag: "v0.3.0".to_owned(),
                name: None,
                html_url: "https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/v0.3.0"
                    .to_owned(),
            }
        );
        let fallback =
            parse_release_json(r#"{"tag_name":"v0.3.0","html_url":"javascript:alert(1)"}"#)
                .expect("release with fallback url");
        assert!(fallback.html_url.starts_with("https://github.com/"));
        assert!(parse_release_json(r#"{"html_url":"https://github.com/x"}"#).is_err());
    }
}
