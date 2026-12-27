//! The daemon's configuration file.
//!
//! Kept deliberately small and explicit: an identity, where received files go,
//! and how often to browse. Everything has a default, so a missing file is not an
//! error — the daemon should start on a fresh machine without being configured
//! first.
//!
//! The file lives at `mcl/config.toml` in the per-user configuration directory
//! (`%APPDATA%\mcl\config.toml` on Windows, `~/.config/mcl/config.toml`
//! elsewhere) and looks like this:
//!
//! ```toml
//! [identity]
//! did = "0F1E2D3C"
//!
//! [receiving]
//! directory = "~/Downloads"
//!
//! [discovery]
//! interval_ms = 2000
//!
//! [hyperconnect]
//! enabled = true
//! auto_accept = false
//! send_timeout_seconds = 300
//! ```

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Device id this daemon presents by default: the one the vendor app uses for
/// this Mac, as recorded in its log.
pub const DEFAULT_DID: &str = "0F1E2D3C";

/// Directory received files land in when nothing is configured.
pub const DEFAULT_RECEIVE_DIR: &str = "~/Downloads";

/// Default browse interval, matching the vendor stack's own cadence.
pub const DEFAULT_INTERVAL_MS: u64 = 2000;

/// Default timeout for one outgoing transfer.
pub const DEFAULT_SEND_TIMEOUT_SECONDS: u64 = 300;

/// Something that went wrong loading or checking the configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// Path that failed.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// The file was not valid TOML or did not match the schema.
    #[error("cannot parse {path}: {source}")]
    Parse {
        /// Path that failed.
        path: PathBuf,
        /// Underlying error.
        source: toml::de::Error,
    },
    /// A value was present but unusable.
    #[error("{0}")]
    Invalid(String),
}

/// The whole configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Identity settings.
    pub identity: Identity,
    /// Where files go.
    pub receiving: Receiving,
    /// Discovery settings.
    pub discovery: Discovery,
    /// Vendor-SDK backend settings.
    pub hyperconnect: Hyperconnect,
}

/// Who this daemon claims to be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Identity {
    /// Long or short form device id.
    pub did: String,
}

/// Where received files are written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Receiving {
    /// Destination directory; `~` is expanded.
    pub directory: String,
}

/// How discovery behaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Discovery {
    /// Browse interval in milliseconds.
    pub interval_ms: u64,
    /// Whether any Xiaomi device on the LAN can discover this computer via
    /// multicast mDNS. Off by default so only same-account devices receive
    /// unicast mDNS replies and can connect.
    pub discoverable_by_everyone: bool,
}

/// How the transitional vendor-SDK backend behaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hyperconnect {
    /// Whether `serve` starts the vendor backend at all.
    pub enabled: bool,
    /// Accept incoming transfers without waiting for `mcl accept`.
    ///
    /// Off by default: accepting a transfer from an unknown device is a trust
    /// decision, and the vendor stack surfaces it to the user for a reason.
    pub auto_accept: bool,
    /// How long `mcl send` waits for a terminal state.
    pub send_timeout_seconds: u64,
}

impl Default for Identity {
    fn default() -> Self {
        Self {
            did: DEFAULT_DID.to_owned(),
        }
    }
}

impl Default for Receiving {
    fn default() -> Self {
        Self {
            directory: DEFAULT_RECEIVE_DIR.to_owned(),
        }
    }
}

impl Default for Discovery {
    fn default() -> Self {
        Self {
            interval_ms: DEFAULT_INTERVAL_MS,
            discoverable_by_everyone: false,
        }
    }
}

impl Default for Hyperconnect {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_accept: false,
            send_timeout_seconds: DEFAULT_SEND_TIMEOUT_SECONDS,
        }
    }
}

impl Config {
    /// `~/.config/mcl/config.toml` on macOS and Unix, `%APPDATA%\mcl\config.toml`
    /// on Windows. The path is always absolute.
    #[must_use]
    pub fn default_path() -> PathBuf {
        mc_core::paths::config_dir().join("config.toml")
    }

    /// Loads the configuration, falling back to defaults when the file is absent.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(source) => {
                return Err(ConfigError::Read {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        let config: Self = toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        config.validate()?;
        Ok(config)
    }

    /// Renders the configuration back to TOML with a leading comment.
    #[must_use]
    pub fn to_toml(&self) -> String {
        let body = toml::to_string_pretty(self).unwrap_or_default();
        format!("# mcl configuration\n# created by `mcl config --init`\n\n{body}")
    }

    /// Checks the values are usable.
    pub fn validate(&self) -> Result<(), ConfigError> {
        // Accept either id form; the codec rejects everything else.
        if mc_proto::did::DidShort::parse(&self.identity.did).is_err()
            && mc_proto::did::DidLong::parse(&self.identity.did).is_err()
        {
            return Err(ConfigError::Invalid(format!(
                "identity.did `{}` is neither a short nor a long device id",
                self.identity.did
            )));
        }
        if self.discovery.interval_ms < 100 {
            return Err(ConfigError::Invalid(
                "discovery.interval_ms must be at least 100".to_owned(),
            ));
        }
        if self.receiving.directory.trim().is_empty() {
            return Err(ConfigError::Invalid(
                "receiving.directory must not be empty".to_owned(),
            ));
        }
        if self.hyperconnect.send_timeout_seconds < 5 {
            return Err(ConfigError::Invalid(
                "hyperconnect.send_timeout_seconds must be at least 5".to_owned(),
            ));
        }
        Ok(())
    }

    /// The configured device id, resolved to its short form.
    pub fn device_id(&self) -> Result<mc_proto::did::DidShort, ConfigError> {
        if let Ok(short) = mc_proto::did::DidShort::parse(&self.identity.did) {
            return Ok(short);
        }
        mc_proto::did::DidLong::parse(&self.identity.did)
            .map(|long| long.short())
            .map_err(|error| ConfigError::Invalid(error.to_string()))
    }

    /// The receive directory with `~` expanded.
    #[must_use]
    pub fn receive_directory(&self) -> PathBuf {
        expand_home(&self.receiving.directory)
    }

    /// The browse interval.
    #[must_use]
    pub fn interval(&self) -> Duration {
        Duration::from_millis(self.discovery.interval_ms)
    }
}

/// The user's home directory (`$HOME`, falling back to `%USERPROFILE%` on
/// Windows), or the current directory when it is unknown.
#[must_use]
pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// Expands a leading `~` to the home directory.
#[must_use]
pub fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && (std::env::var_os("HOME").is_some() || std::env::var_os("USERPROFILE").is_some())
    {
        return home_dir().join(rest);
    }
    if path == "~"
        && (std::env::var_os("HOME").is_some() || std::env::var_os("USERPROFILE").is_some())
    {
        return home_dir();
    }
    PathBuf::from(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_usable() {
        let config = Config::default();
        assert_eq!(config.identity.did, DEFAULT_DID);
        assert_eq!(config.receiving.directory, DEFAULT_RECEIVE_DIR);
        assert_eq!(config.discovery.interval_ms, DEFAULT_INTERVAL_MS);
        assert!(config.validate().is_ok());
        assert_eq!(config.device_id().unwrap().to_text(), DEFAULT_DID);
        assert_eq!(config.interval(), Duration::from_millis(2000));
    }

    #[test]
    fn a_missing_file_yields_defaults() {
        let path = std::env::temp_dir().join("mcl-config-definitely-absent.toml");
        let _ = std::fs::remove_file(&path);
        let config = Config::load(&path).expect("defaults");
        assert_eq!(config, Config::default());
    }

    #[test]
    fn round_trips_through_toml() {
        let config = Config {
            identity: Identity {
                did: "Gis8TVpr".to_owned(),
            },
            receiving: Receiving {
                directory: "/tmp/downloads".to_owned(),
            },
            discovery: Discovery {
                interval_ms: 500,
                discoverable_by_everyone: false,
            },
            hyperconnect: Hyperconnect {
                enabled: false,
                auto_accept: true,
                send_timeout_seconds: 42,
            },
        };
        let text = config.to_toml();
        assert!(text.starts_with("# mcl configuration"));
        let parsed: Config = toml::from_str(&text).expect("parses");
        assert_eq!(parsed, config);
        // The long form resolves to the same short id as the phone's.
        assert_eq!(parsed.device_id().unwrap().to_text(), "1A2B3C4D");
    }

    #[test]
    fn partial_files_take_defaults_for_absent_fields() {
        let config: Config =
            toml::from_str("[receiving]\ndirectory = \"/tmp/x\"\n").expect("parses");
        assert_eq!(config.receiving.directory, "/tmp/x");
        assert_eq!(config.identity.did, DEFAULT_DID);
        assert_eq!(config.discovery.interval_ms, DEFAULT_INTERVAL_MS);
    }

    #[test]
    fn the_hyperconnect_section_defaults_to_manual_acceptance() {
        let hyperconnect = Hyperconnect::default();
        assert!(hyperconnect.enabled);
        assert!(!hyperconnect.auto_accept);
        assert_eq!(
            hyperconnect.send_timeout_seconds,
            DEFAULT_SEND_TIMEOUT_SECONDS
        );
    }

    #[test]
    fn an_absurd_send_timeout_is_rejected() {
        let config = Config {
            hyperconnect: Hyperconnect {
                send_timeout_seconds: 1,
                ..Hyperconnect::default()
            },
            ..Config::default()
        };
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn an_invalid_device_id_is_rejected() {
        let config = Config {
            identity: Identity {
                did: "not-an-id".to_owned(),
            },
            ..Config::default()
        };
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn an_absurd_interval_is_rejected() {
        let config = Config {
            discovery: Discovery {
                interval_ms: 10,
                discoverable_by_everyone: false,
            },
            ..Config::default()
        };
        assert!(matches!(config.validate(), Err(ConfigError::Invalid(_))));
    }

    #[test]
    fn unknown_keys_are_refused_rather_than_ignored() {
        // A typo silently taking a default would be worse than an error.
        let result: Result<Config, _> =
            toml::from_str("[receiving]\ndirectory = \"/tmp\"\nbad = 1\n");
        assert!(result.is_err());
    }

    #[test]
    fn home_expansion_only_touches_a_leading_tilde() {
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            assert_eq!(expand_home("~/Downloads"), home.join("Downloads"));
            assert_eq!(expand_home("~"), home);
        }
        assert_eq!(expand_home("/abs/path"), PathBuf::from("/abs/path"));
        assert_eq!(expand_home("relative"), PathBuf::from("relative"));
        // A tilde that is not the first component is left alone.
        assert_eq!(expand_home("/a/~/b"), PathBuf::from("/a/~/b"));
    }
}
