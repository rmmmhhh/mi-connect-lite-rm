//! GitHub release update check for the Windows shell.

use std::time::Duration;

/// Public release feed. GitHub returns 404 while the repository is private.
const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/rmmmhhh/mi-connect-lite-rm/releases/latest";
/// Fallback page when a release payload has no usable HTML URL.
const RELEASES_URL: &str = "https://github.com/rmmmhhh/mi-connect-lite-rm/releases";

/// The fields of a GitHub release the shell needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// Release tag, e.g. `v0.3.0`.
    pub tag: String,
    /// Browser URL for the release page.
    pub html_url: String,
}

/// Fetches the latest GitHub release on a background thread.
pub fn fetch_latest() -> Result<ReleaseInfo, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(concat!("MiConnectLite/", env!("CARGO_PKG_VERSION")))
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into();
    let response = agent
        .get(LATEST_RELEASE_URL)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|error| format!("网络请求失败：{error}"))?;
    let status = response.status().as_u16();
    let body = response
        .into_body()
        .read_to_string()
        .map_err(|error| format!("读取响应失败：{error}"))?;
    if status != 200 {
        return Err(match status {
            404 => "未找到 Release（仓库未公开或尚未发布）".to_owned(),
            403 => "GitHub API 访问受限（HTTP 403）".to_owned(),
            other => format!("更新服务返回 HTTP {other}"),
        });
    }
    parse_release(&body)
}

/// Parses the small subset of the GitHub release JSON the shell uses.
fn parse_release(body: &str) -> Result<ReleaseInfo, String> {
    let json: serde_json::Value =
        serde_json::from_str(body).map_err(|error| format!("响应解析失败：{error}"))?;
    let tag = json
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .filter(|tag| !tag.is_empty())
        .ok_or_else(|| "更新响应缺少版本号".to_owned())?
        .to_owned();
    let html_url = json
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .filter(|url| **url == format!("{RELEASES_URL}/tag/{tag}"))
        .unwrap_or(RELEASES_URL)
        .to_owned();
    Ok(ReleaseInfo { tag, html_url })
}

/// Whether `latest` is numerically newer than `current` (e.g. `v0.3.0` > `0.2.0`).
///
/// Dotted numeric components are compared; a leading `v` and pre-release
/// suffixes are ignored. Missing components count as zero.
pub fn is_newer(latest: &str, current: &str) -> bool {
    fn parts(version: &str) -> [u64; 4] {
        let mut out = [0; 4];
        let start = version.trim_start_matches(['v', 'V']);
        let core = start.split(['-', '+']).next().unwrap_or(start);
        for (slot, piece) in out.iter_mut().zip(core.split('.')) {
            let numeric: String = piece.chars().take_while(char::is_ascii_digit).collect();
            *slot = numeric.parse().unwrap_or(0);
        }
        out
    }
    parts(latest) > parts(current)
}

#[cfg(test)]
mod tests {
    use super::{ReleaseInfo, is_newer, parse_release};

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
        let release = parse_release(
            r#"{"tag_name":"v0.3.0","html_url":"https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/v0.3.0"}"#,
        )
        .expect("release");
        assert_eq!(
            release,
            ReleaseInfo {
                tag: "v0.3.0".to_owned(),
                html_url: "https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/v0.3.0"
                    .to_owned(),
            }
        );
        let fallback = parse_release(r#"{"tag_name":"v0.3.0","html_url":"javascript:alert(1)"}"#)
            .expect("release with fallback url");
        assert_eq!(fallback.html_url, super::RELEASES_URL);
        let other = parse_release(r#"{"tag_name":"0.2.2","html_url":"https://github.com/CakeAL/mi-connect-lite/releases/tag/0.2.2"}"#).unwrap();
        assert_eq!(other.html_url, super::RELEASES_URL);
        assert!(is_newer("0.2.2", "0.2.1"));
        assert!(parse_release(r#"{"html_url":"https://github.com/x"}"#).is_err());
    }
}
