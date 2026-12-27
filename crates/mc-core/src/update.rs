//! Shared GitHub release update check parsing and semantic version comparison.
//!
//! Both the macOS Swift client and the Windows GPUI shell use this module as
//! the single source of truth for release metadata URLs, version ordering,
//! safe link validation, and HTTP error mapping.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

/// GitHub Releases API endpoint for the latest published release.
pub const LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/rmmmhhh/mi-connect-lite-rm/releases/latest";

/// Fallback GitHub Releases web page when a release payload lacks a safe URL.
pub const RELEASES_URL: &str = "https://github.com/rmmmhhh/mi-connect-lite-rm/releases";

/// Parsed subset of a GitHub release payload needed by desktop clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    /// Release tag, e.g. `v0.3.0`.
    pub tag: String,
    /// Optional human-readable release title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Validated `https://github.com/...` URL for the release page.
    pub html_url: String,
}

/// Outcome of evaluating a GitHub `/releases/latest` HTTP response against the
/// running application version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateEvaluation {
    /// The running version is already up to date (or no release exists yet).
    UpToDate {
        /// Latest release tag when one was returned (`None` on HTTP 404).
        latest_tag: Option<String>,
    },
    /// A newer GitHub release is available.
    UpdateAvailable {
        /// Normalized release tag (e.g. `v0.3.0`).
        latest_version: String,
        /// Validated browser URL for the release page.
        release_url: String,
        /// Optional release title.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// The check failed with a human-readable diagnostic message.
    Failed {
        /// Localized error message for display.
        message: String,
    },
}

/// Compares two dotted numeric version strings (ignoring a leading `v`/`V` and
/// pre-release/build suffixes such as `-rc.1` or `+meta`). Missing trailing
/// components count as zero.
#[must_use]
pub fn compare_versions(lhs: &str, rhs: &str) -> Ordering {
    fn parse_parts(version: &str) -> [u64; 4] {
        let mut out = [0_u64; 4];
        let trimmed = version.trim().trim_start_matches(['v', 'V']);
        let core = trimmed.split(['-', '+']).next().unwrap_or(trimmed);
        for (slot, piece) in out.iter_mut().zip(core.split('.')) {
            let numeric: String = piece.chars().take_while(char::is_ascii_digit).collect();
            *slot = numeric.parse().unwrap_or(0);
        }
        out
    }

    parse_parts(lhs).cmp(&parse_parts(rhs))
}

/// Returns `true` when `latest` is strictly newer than `current`.
#[must_use]
pub fn is_newer(latest: &str, current: &str) -> bool {
    compare_versions(latest, current) == Ordering::Greater
}

/// Maps a non-200 HTTP status from GitHub's releases API to a clear error text.
#[must_use]
pub fn http_status_error(status: u16) -> String {
    match status {
        404 => "未找到 Release（仓库未公开或尚未发布）".to_owned(),
        403 | 429 => "GitHub API 访问受限，请稍后再试或直接访问 GitHub".to_owned(),
        other => format!("更新服务返回 HTTP {other}"),
    }
}

/// Parses a GitHub `/releases/latest` JSON payload and rejects non-GitHub URLs.
pub fn parse_release_json(body: &str) -> Result<ReleaseInfo, String> {
    let json: serde_json::Value =
        serde_json::from_str(body).map_err(|error| format!("响应解析失败：{error}"))?;
    let tag = json
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .ok_or_else(|| "更新响应缺少版本号".to_owned())?
        .to_owned();
    let name = json
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    let html_url = json
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|url| url.starts_with("https://github.com/"))
        .unwrap_or(RELEASES_URL)
        .to_owned();
    Ok(ReleaseInfo {
        tag,
        name,
        html_url,
    })
}

/// Evaluates an HTTP response from GitHub's latest-release endpoint against
/// `current_version`.
#[must_use]
pub fn evaluate_release_response(
    status: u16,
    body: &str,
    current_version: &str,
) -> UpdateEvaluation {
    if status == 404 {
        return UpdateEvaluation::UpToDate { latest_tag: None };
    }
    if status != 200 {
        return UpdateEvaluation::Failed {
            message: http_status_error(status),
        };
    }
    match parse_release_json(body) {
        Ok(release) => {
            if is_newer(&release.tag, current_version) {
                UpdateEvaluation::UpdateAvailable {
                    latest_version: release.tag,
                    release_url: release.html_url,
                    title: release.name,
                }
            } else {
                UpdateEvaluation::UpToDate {
                    latest_tag: Some(release.tag),
                }
            }
        }
        Err(message) => UpdateEvaluation::Failed { message },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_dotted_versions_and_ignores_prefixes_and_prerelease() {
        assert_eq!(compare_versions("0.1.0", "v0.1.0"), Ordering::Equal);
        assert!(is_newer("v0.3.0", "0.2.0"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("v0.1.1-beta.1", "0.1.0"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.2.0", "0.2.1"));
        assert!(!is_newer("v0.2.0-rc.1", "0.2.0"));
    }

    #[test]
    fn parses_release_json_and_rejects_unsafe_links() {
        let release = parse_release_json(
            r#"{"tag_name":"v0.3.0","name":"Release 0.3.0","html_url":"https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/v0.3.0"}"#,
        )
        .expect("release");
        assert_eq!(
            release,
            ReleaseInfo {
                tag: "v0.3.0".to_owned(),
                name: Some("Release 0.3.0".to_owned()),
                html_url: "https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/v0.3.0"
                    .to_owned(),
            }
        );
        let fallback =
            parse_release_json(r#"{"tag_name":"v0.3.0","html_url":"javascript:alert(1)"}"#)
                .expect("release with fallback url");
        assert_eq!(fallback.html_url, RELEASES_URL);
        assert!(parse_release_json(r#"{"html_url":"https://github.com/x"}"#).is_err());
    }

    #[test]
    fn evaluates_http_responses_consistently() {
        assert_eq!(
            evaluate_release_response(404, "", "0.2.1"),
            UpdateEvaluation::UpToDate { latest_tag: None }
        );
        assert!(matches!(
            evaluate_release_response(429, "", "0.2.1"),
            UpdateEvaluation::Failed { .. }
        ));
        assert_eq!(
            evaluate_release_response(
                200,
                r#"{"tag_name":"v0.3.0","html_url":"https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/v0.3.0"}"#,
                "0.2.1"
            ),
            UpdateEvaluation::UpdateAvailable {
                latest_version: "v0.3.0".to_owned(),
                release_url: "https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/v0.3.0"
                    .to_owned(),
                title: None,
            }
        );
    }
}
