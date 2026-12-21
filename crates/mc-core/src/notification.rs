//! Cross-platform `HyperOS` cross-device notification sync (`notifi_trans`).
//!
//! `com.milink.service` (`com.xiaomi.dist.notification`) transports lock-screen
//! phone notifications over the same-account `00150323` `MessageCenter` mesh
//! using dynamic topic `"notifi_trans"` and UTF-8 JSON [`MessageEntity`] frames.
//!
//! Notification transport and subscription flow:
//!
//! 1. While notification sync is enabled, local device advertises
//!    `com.milink.service:NotificationTrans` together with `TYPE_PAD` (`2`)
//!    in its `00150323` `TrustedDeviceInfo` (the ordinary computer identity
//!    stays `14`). `HyperOS` accepts subscriptions with the computer type, but
//!    only routes lock-screen pushes over the LAN when the notification frame
//!    uses `TYPE_PAD` + `NotificationTrans`; every secondary registration
//!    (mirror pre-cast, camera sync, replies) must keep that same identity.
//! 2. After `00150323` `MeshSynced`, the client publishes `sub` requests in small
//!    batches on topic `"notifi_trans"` (`base = [0x00]`, `extend = JSON`):
//!    `{"className":"noti_trans","methodName":"sub","data":{"app_list":[{"packageName":"..."}]}}`.
//!    Packages are loaded from the user-editable JSON file
//!    `notification-apps.json` (initialized with common apps on first run).
//! 3. On first subscription, the phone pops up a native confirmation dialog and
//!    returns `sub_callback` with `code = -2` (`NO_PERMISSION`). Once the user
//!    approves, a subsequent `sub` returns `code = 1` (`SUCCESS`).
//! 4. Whenever the phone is locked or screen-off (`isKeyguardLocked() || !isInteractive()`),
//!    forwarded notifications arrive on topic `"notifi_trans"` with
//!    `className = "noti_post"`, `methodName = "trans"`, `data.message = NotificationMessage`.

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// Lyra `MessageCenter` dynamic topic name used by `com.xiaomi.dist.notification`.
pub const TOPIC_NOTIFI_TRANS: &str = "notifi_trans";

/// `ServiceInfoFrame` app name for `NotificationTrans`.
pub const SERVICE_APP_NOTIFICATION_TRANS: &str = "com.milink.service";

/// `ServiceInfoFrame` service name for `NotificationTrans`.
pub const SERVICE_NAME_NOTIFICATION_TRANS: &str = "NotificationTrans";

/// `ServiceData` bytes advertising a pad-compatible notification receiver with
/// switch enabled (`version = 1`, TLV `tag = 3, len = 1, value = 1`).
pub const SERVICE_DATA_NOTIFICATION_TRANS: [u8; 4] = [0x01, 0x03, 0x01, 0x01];

/// `MessageEntity.className` for client -> phone subscription / action requests.
pub const CLASS_NOTI_TRANS: &str = "noti_trans";
/// `MessageEntity.className` for phone -> client notification delivery.
pub const CLASS_NOTI_POST: &str = "noti_post";
/// `MessageEntity.className` for `sub` responses.
pub const CLASS_SUB_CALLBACK: &str = "sub_callback";
/// `MessageEntity.className` for `un_sub` responses.
pub const CLASS_UN_SUB_CALLBACK: &str = "un_sub_callback";
/// `MessageEntity.className` for `query` responses.
pub const CLASS_QUERY_CALLBACK: &str = "query_callback";

/// `NotificationTransServiceImpl` result code: success.
pub const CODE_SUCCESS: i32 = 1;
/// `NotificationTransServiceImpl` result code: failure.
pub const CODE_FAIL: i32 = 0;
/// `NotificationTransServiceImpl` result code: device or connectivity switch is off.
pub const CODE_SWITCH_OFF: i32 = -1;
/// `NotificationTransServiceImpl` result code: waiting for user approval on the phone.
pub const CODE_NO_PERMISSION: i32 = -2;
/// `NotificationTransServiceImpl` result code: encryption key not enabled (cloud path).
pub const CODE_NO_ENCRYPTION_KEY: i32 = -3;

/// Per-app subscription result code: subscribed successfully.
pub const APP_RESULT_SUCCESS: i32 = 1;
/// Per-app subscription result code: app is not installed on the phone.
pub const APP_RESULT_UNINSTALLED: i32 = -20001;

/// Filename of the user-editable JSON notification subscription config inside
/// the per-user `mcl` configuration directory.
pub const NOTIFICATION_CONFIG_FILENAME: &str = "notification-apps.json";

/// Default Android apps `(package_name, display_name)` written when initializing
/// `notification-apps.json`.
///
/// The phone's `SubscriptionManager` silently skips uninstalled packages
/// (`resultCode = -20001`) and subscribes to every installed package in this
/// list. Covers messaging, work, delivery, ride-hailing, express parcels, SMS
/// verification codes, email, and social apps.
pub const DEFAULT_SUBSCRIBED_APPS: &[(&str, &str)] = &[
    // 短信与核心通讯
    ("com.android.mms", "短信"),
    ("com.tencent.mm", "微信"),
    ("com.tencent.mobileqq", "QQ"),
    ("com.ss.android.lark", "飞书"),
    ("com.alibaba.android.rimet", "钉钉"),
    ("com.tencent.wework", "企业微信"),
    // 外卖、打车、快递与出行
    ("com.sankuai.meituan", "美团"),
    ("com.sankuai.meituan.takeoutnew", "美团外卖"),
    ("me.ele", "饿了么"),
    ("com.sdu.didi.psnger", "滴滴出行"),
    ("com.autonavi.minimap", "高德地图"),
    ("com.baidu.BaiduMap", "百度地图"),
    ("com.cainiao.wireless", "菜鸟"),
    ("com.sf.activity", "顺丰速运"),
    ("com.MobileTicket", "铁路12306"),
    // 支付与购物
    ("com.eg.android.AlipayGphone", "支付宝"),
    ("com.taobao.taobao", "淘宝"),
    ("com.jingdong.app.mall", "京东"),
    ("com.xunmeng.pinduoduo", "拼多多"),
    // 国际通讯与社区
    ("org.telegram.messenger", "Telegram"),
    ("org.telegram.messenger.web", "Telegram"),
    ("com.whatsapp", "WhatsApp"),
    ("com.discord", "Discord"),
    ("com.Slack", "Slack"),
    ("jp.naver.line.android", "LINE"),
    ("com.xingin.xhs", "小红书"),
    ("com.sina.weibo", "微博"),
    ("com.ss.android.ugc.aweme", "抖音"),
    ("tv.danmaku.bili", "哔哩哔哩"),
    ("com.zhihu.android", "知乎"),
    ("com.twitter.android", "X"),
    ("com.instagram.android", "Instagram"),
    // 邮件与效率
    ("com.android.email", "电子邮件"),
    ("com.tencent.androidqqmail", "QQ邮箱"),
    ("com.netease.mail", "网易邮箱"),
    ("com.google.android.gm", "Gmail"),
    ("com.microsoft.office.outlook", "Outlook"),
    ("com.miui.notes", "笔记"),
    ("com.android.calendar", "日历"),
];

/// Returns the default list of Android package names to subscribe to.
#[must_use]
pub fn default_subscribed_packages() -> Vec<String> {
    DEFAULT_SUBSCRIBED_APPS
        .iter()
        .map(|(pkg, _)| (*pkg).to_owned())
        .collect()
}

/// Returns the default structured app entries written into `notification-apps.json`.
#[must_use]
pub fn default_notification_app_entries() -> Vec<NotificationAppEntry> {
    DEFAULT_SUBSCRIBED_APPS
        .iter()
        .map(|(pkg, name)| NotificationAppEntry {
            package: (*pkg).to_owned(),
            name: Some((*name).to_owned()),
            enabled: true,
        })
        .collect()
}

/// Maps a known Android package name to a concise human-readable app name.
#[must_use]
pub fn display_name_for_package(package: &str) -> Option<&'static str> {
    if package == "com.android.incallui" {
        return Some("电话");
    }
    DEFAULT_SUBSCRIBED_APPS
        .iter()
        .find_map(|(pkg, name)| (*pkg == package).then_some(*name))
}

/// None keeps the legacy "all same-account devices" behavior. An explicit
/// map is a fixed selection, including the empty selection. Names are for
/// offline display only. IDs are matched after same-account authentication.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct NotificationSources(pub Option<std::collections::BTreeMap<String, String>>);

impl NotificationSources {
    /// Whether this device is included in the user's selection.
    #[must_use]
    pub fn includes(&self, did: &str) -> bool {
        self.0
            .as_ref()
            .is_none_or(|ids| ids.contains_key(&did.to_ascii_uppercase()))
    }

    /// An empty explicit selection never means all devices.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(std::collections::BTreeMap::is_empty)
    }
}

/// Validates whether `package` has a safe Android package name shape.
#[must_use]
pub fn is_valid_package_name(package: &str) -> bool {
    let trimmed = package.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 255
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_'))
}

const fn default_true() -> bool {
    true
}

/// One user-editable app subscription entry inside `notification-apps.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotificationAppEntry {
    /// Android package name (e.g. `"com.tencent.mm"`).
    pub package: String,
    /// Optional human-readable label displayed in notifications and window titles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether notifications from this app should be subscribed (`true` by default).
    pub enabled: bool,
}

impl<'de> Deserialize<'de> for NotificationAppEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RawEntry {
            Bare(String),
            Detailed {
                package: String,
                #[serde(default)]
                name: Option<String>,
                #[serde(default = "default_true")]
                enabled: bool,
            },
        }
        match RawEntry::deserialize(deserializer)? {
            RawEntry::Bare(package) => {
                let pkg = package.trim().to_owned();
                let name = display_name_for_package(&pkg).map(str::to_owned);
                Ok(Self {
                    package: pkg,
                    name,
                    enabled: true,
                })
            }
            RawEntry::Detailed {
                package,
                name,
                enabled,
            } => Ok(Self {
                package: package.trim().to_owned(),
                name: name.and_then(|n| {
                    let trimmed = n.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_owned())
                }),
                enabled,
            }),
        }
    }
}

/// User-editable JSON configuration for lock-screen notification subscriptions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationSubscriptionConfig {
    /// Automatically copy extracted SMS verification codes to the local clipboard.
    #[serde(default = "default_true")]
    pub auto_copy_verify_code: bool,
    /// Optionally merge recently used apps queried from the phone in addition to `apps`.
    #[serde(default)]
    pub include_recent_apps: bool,
    /// Subscribed Android apps list.
    #[serde(default = "default_notification_app_entries")]
    pub apps: Vec<NotificationAppEntry>,
}

impl Default for NotificationSubscriptionConfig {
    fn default() -> Self {
        Self {
            auto_copy_verify_code: true,
            include_recent_apps: false,
            apps: default_notification_app_entries(),
        }
    }
}

impl NotificationSubscriptionConfig {
    /// Parses a JSON string as either a full config object or a bare JSON array of
    /// package names / entry objects.
    pub fn from_json_str(raw: &str) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RawConfig {
            Full(NotificationSubscriptionConfig),
            List(Vec<NotificationAppEntry>),
        }
        match serde_json::from_str::<RawConfig>(raw)? {
            RawConfig::Full(cfg) => Ok(cfg),
            RawConfig::List(apps) => Ok(Self {
                apps,
                ..Self::default()
            }),
        }
    }

    /// Serializes this configuration to formatted, human-editable UTF-8 JSON.
    #[must_use]
    pub fn to_pretty_json(&self) -> String {
        let mut out = serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_owned());
        out.push('\n');
        out
    }

    /// Returns the deduplicated, validated list of enabled Android package names,
    /// preserving the order defined in `apps`.
    #[must_use]
    pub fn enabled_packages(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for entry in &self.apps {
            if !entry.enabled {
                continue;
            }
            let pkg = entry.package.trim();
            if is_valid_package_name(pkg) && seen.insert(pkg.to_owned()) {
                out.push(pkg.to_owned());
            }
        }
        out
    }

    /// Returns whether `package` is explicitly enabled in `apps`.
    #[must_use]
    pub fn allows_package(&self, package: &str) -> bool {
        let trimmed = package.trim();
        is_valid_package_name(trimmed)
            && self
                .apps
                .iter()
                .any(|entry| entry.enabled && entry.package.trim() == trimmed)
    }

    /// Merges enabled configured packages with optional extra packages (such as
    /// phone recent apps when `include_recent_apps` is enabled).
    #[must_use]
    pub fn merged_packages(&self, extra: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut out = self.enabled_packages();
        let mut seen: HashSet<String> = out.iter().cloned().collect();
        for raw in extra {
            let pkg = raw.trim();
            if is_valid_package_name(pkg) && seen.insert(pkg.to_owned()) {
                out.push(pkg.to_owned());
            }
        }
        out
    }

    /// Resolves a human-readable display name for `package`, preferring custom names
    /// configured in `apps`, then built-in common names, then the raw package name.
    #[must_use]
    pub fn display_name_for(&self, package: &str) -> String {
        let trimmed = package.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        if let Some(custom) = self.apps.iter().find_map(|entry| {
            (entry.package.trim() == trimmed)
                .then_some(entry.name.as_deref())
                .flatten()
                .map(str::trim)
                .filter(|name| !name.is_empty())
        }) {
            return custom.to_owned();
        }
        display_name_for_package(trimmed).map_or_else(|| trimmed.to_owned(), str::to_owned)
    }
}

/// An explicit per-phone selection. Empty means receive no notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneAppSelection {
    /// Last display name, so offline phones can still be edited.
    pub device_name: String,
    /// Saved choices, including unchecked items imported from the phone.
    pub apps: Vec<NotificationAppEntry>,
}

/// Device IDs are normalized to uppercase. Missing keys inherit the global list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NotificationProfiles(pub std::collections::BTreeMap<String, PhoneAppSelection>);

impl NotificationProfiles {
    /// Use exactly the checked packages on customized devices.
    #[must_use]
    pub fn config_for<'a>(
        &self,
        did: &str,
        defaults: &'a NotificationSubscriptionConfig,
    ) -> std::borrow::Cow<'a, NotificationSubscriptionConfig> {
        match self.0.get(&did.to_ascii_uppercase()) {
            None => std::borrow::Cow::Borrowed(defaults),
            Some(saved) => std::borrow::Cow::Owned(NotificationSubscriptionConfig {
                auto_copy_verify_code: defaults.auto_copy_verify_code,
                include_recent_apps: false,
                apps: saved.apps.clone(),
            }),
        }
    }

    /// Reject late, already queued notifications after the selection changes.
    #[must_use]
    pub fn permits(&self, did: &str, package: &str) -> bool {
        self.0.get(&did.to_ascii_uppercase()).is_none_or(|saved| {
            is_valid_package_name(package.trim())
                && saved
                    .apps
                    .iter()
                    .any(|app| app.enabled && app.package.trim() == package.trim())
        })
    }
}

/// Returns whether an inbound notification for `package` is allowed under the
/// current active subscription list (or configured `notification-apps.json`
/// allowlist before the session's subscription list has been resolved).
#[must_use]
pub fn is_package_allowed(
    package: &str,
    active_packages: &[String],
    config: &NotificationSubscriptionConfig,
) -> bool {
    let trimmed = package.trim();
    if trimmed.is_empty() {
        return false;
    }
    if !active_packages.is_empty() {
        return active_packages.iter().any(|pkg| pkg.trim() == trimmed);
    }
    config.allows_package(trimmed)
}

/// Computes deduplicated, valid Android package names present in
/// `remote_packages` (from `query_callback`) that are no longer part of
/// `desired_packages`, preserving the phone's order.
#[must_use]
pub fn stale_subscribed_packages(
    remote_packages: &[String],
    desired_packages: &[String],
) -> Vec<String> {
    let desired: HashSet<&str> = desired_packages
        .iter()
        .map(|pkg| pkg.trim())
        .filter(|pkg| !pkg.is_empty())
        .collect();
    let mut seen = HashSet::new();
    let mut stale = Vec::new();
    for raw in remote_packages {
        let pkg = raw.trim();
        if is_valid_package_name(pkg) && !desired.contains(pkg) && seen.insert(pkg.to_owned()) {
            stale.push(pkg.to_owned());
        }
    }
    stale
}

/// Errors encountered while reading, initializing, or parsing `notification-apps.json`.
#[derive(Debug)]
pub enum NotificationConfigError {
    /// Filesystem read or write failed.
    Io {
        /// Target file path.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// JSON syntax or schema error in the user's file.
    Parse {
        /// Target file path.
        path: PathBuf,
        /// Underlying JSON error.
        source: serde_json::Error,
    },
}

impl fmt::Display for NotificationConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "无法读写通知订阅配置 {}: {source}", path.display())
            }
            Self::Parse { path, source } => {
                write!(f, "通知订阅配置 {} JSON 格式错误: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for NotificationConfigError {}

/// Ensures `path` exists by writing the default JSON template if absent, returning `path`.
pub fn ensure_config_file(path: &Path) -> Result<PathBuf, NotificationConfigError> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| NotificationConfigError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        }
        let default_json = NotificationSubscriptionConfig::default().to_pretty_json();
        std::fs::write(path, default_json).map_err(|source| NotificationConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    Ok(path.to_path_buf())
}

/// Loads `notification-apps.json` from `path`, automatically creating it with the
/// default common apps list when the file does not yet exist.
pub fn load_or_init_config(
    path: &Path,
) -> Result<NotificationSubscriptionConfig, NotificationConfigError> {
    match std::fs::read_to_string(path) {
        Ok(raw) => NotificationSubscriptionConfig::from_json_str(&raw).map_err(|source| {
            NotificationConfigError::Parse {
                path: path.to_path_buf(),
                source,
            }
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let _ = ensure_config_file(path)?;
            Ok(NotificationSubscriptionConfig::default())
        }
        Err(source) => Err(NotificationConfigError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// A synced phone notification delivered over `notifi_trans`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneNotification {
    /// Monotonic sequence assigned by the phone's `MessageNumberImpl`.
    #[serde(rename = "messageNumber", default)]
    pub message_number: i32,
    /// Phone's Lyra short device ID.
    #[serde(rename = "senderDeviceId", default)]
    pub sender_device_id: String,
    /// Target (local Mac/PC) Lyra short device ID.
    #[serde(rename = "targetDeviceId", default)]
    pub target_device_id: String,
    /// Source Android package name (e.g. `"com.tencent.mm"`).
    #[serde(rename = "packageName", default)]
    pub package_name: String,
    /// Android `StatusBarNotification.getId()`.
    #[serde(rename = "notificationId", default)]
    pub notification_id: i32,
    /// Phone display / market name (e.g. `"Xiaomi 16"`).
    #[serde(rename = "deviceName", default)]
    pub device_name: String,
    /// Android `StatusBarNotification.getKey()`.
    #[serde(rename = "notificationKey", default)]
    pub notification_key: String,
    /// Optional Android notification category (e.g. `"msg"`, `"call"`).
    #[serde(default)]
    pub category: Option<String>,
    /// Notification title (`android.title`).
    #[serde(default)]
    pub title: String,
    /// Notification body text (`android.text`).
    #[serde(default)]
    pub content: String,
    /// Notification post timestamp in milliseconds since Unix epoch.
    #[serde(default)]
    pub timestamp: i64,
    /// Optional extracted SMS verification code.
    #[serde(rename = "verifyCode", default)]
    pub verify_code: Option<String>,
    /// Optional `HyperOS` focus notification JSON parameter.
    #[serde(rename = "focusParam", default)]
    pub focus_param: Option<String>,
}

impl PhoneNotification {
    /// Returns a human-readable app label for display and window titles.
    #[must_use]
    pub fn app_display_name(&self) -> String {
        display_name_for_package(&self.package_name)
            .map_or_else(|| self.package_name.clone(), str::to_owned)
    }

    /// Whether the notification carries enough user-visible text to present.
    #[must_use]
    pub fn is_displayable(&self) -> bool {
        !self.title.trim().is_empty() || !self.content.trim().is_empty()
    }

    /// Returns whether this notification originates from an Android SMS / MMS app.
    #[must_use]
    pub fn is_sms_source(&self) -> bool {
        if self
            .category
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("sms"))
        {
            return true;
        }
        let pkg = self.package_name.trim();
        pkg.is_empty()
            || matches!(
                pkg,
                "com.android.mms"
                    | "com.xiaomi.mms"
                    | "com.android.messaging"
                    | "com.google.android.apps.messaging"
                    | "com.samsung.android.messaging"
                    | "com.huawei.mms"
                    | "com.hihonor.mms"
            )
    }

    /// Extracts an SMS verification code from either the phone-provided `verifyCode`
    /// field or, for SMS notifications, the notification title and body text.
    #[must_use]
    pub fn extract_verify_code(&self) -> Option<String> {
        if let Some(raw) = self.verify_code.as_deref() {
            let trimmed = raw.trim();
            if is_valid_verify_code(trimmed) {
                return Some(trimmed.to_owned());
            }
        }
        if !self.is_sms_source() {
            return None;
        }
        extract_sms_verify_code(&self.title, &self.content)
    }
}

fn is_valid_verify_code(code: &str) -> bool {
    (4..=8).contains(&code.len())
        && code.bytes().all(|b| b.is_ascii_alphanumeric())
        && code.bytes().any(|b| b.is_ascii_digit())
}

const CJK_OTP_KEYWORDS: &[&str] = &[
    "验证码",
    "校验码",
    "动态码",
    "认证码",
    "随机码",
    "安全码",
    "确认码",
    "登录码",
    "口令码",
    "动态密码",
    "短信码",
    "驗證碼",
    "校驗碼",
    "動態碼",
    "認證碼",
    "隨機碼",
    "安全碼",
];

const ASCII_OTP_KEYWORDS: &[&str] = &[
    "verification code",
    "verify code",
    "security code",
    "login code",
    "one-time code",
    "one-time password",
    "auth code",
    "passcode",
    "otp",
    "2fa",
    "code is",
    "code:",
];

const NON_CODE_PREFIXES: &[&str] = &[
    "尾号", "尾数", "尾號", "尾數", "卡号", "卡號", "账号", "帳號", "账户", "賬戶", "客服", "热线",
    "熱線", "电话", "電話", "拨打", "撥打", "致电", "致電", "满", "滿", "消费", "消費", "余额",
    "餘額", "支出", "收入", "金额", "金額", "￥", "¥", "$",
];

const NON_CODE_SUFFIXES: &[&str] = &[
    "元", "块", "塊", "角", "分钟", "分鐘", "分", "小时", "小時", "秒", "天", "年", "月", "日",
    "号", "號", "%", "折", "万", "萬", "千", "GB", "MB", "KB", "gb", "mb", "kb",
];

/// Extracts a 4–8 digit verification code from SMS title/body text when OTP
/// keywords are present, avoiding phone numbers, card tails, dates, and amounts.
#[must_use]
pub fn extract_sms_verify_code(title: &str, content: &str) -> Option<String> {
    let text = match (title.trim(), content.trim()) {
        ("", "") => return None,
        ("", c) => c.to_owned(),
        (t, "") => t.to_owned(),
        (t, c) => format!("{t}\n{c}"),
    };

    let keyword_spans = find_otp_keyword_spans(&text);
    if keyword_spans.is_empty() {
        return None;
    }

    let bytes = text.as_bytes();
    let mut best: Option<((usize, usize, usize), String)> = None;
    let mut idx = 0;
    while idx < bytes.len() {
        if !bytes[idx].is_ascii_digit() {
            idx += 1;
            continue;
        }
        let start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        let end = idx;
        let len = end - start;
        if !(4..=8).contains(&len) {
            continue;
        }
        if !candidate_boundaries_valid(&text, start, end) {
            continue;
        }
        let Some((effective_dist, raw_dist)) =
            closest_keyword_distance(&text, start, end, &keyword_spans)
        else {
            continue;
        };
        let len_penalty = match len {
            6 => 0,
            4 => 1,
            _ => 2,
        };
        let score = (effective_dist, len_penalty, raw_dist);
        if best
            .as_ref()
            .is_none_or(|(best_score, _)| score < *best_score)
        {
            best = Some((score, text[start..end].to_owned()));
        }
    }
    best.map(|(_, code)| code)
}

fn find_otp_keyword_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    for kw in CJK_OTP_KEYWORDS {
        let mut search_from = 0;
        while let Some(rel) = text[search_from..].find(kw) {
            let start = search_from + rel;
            let end = start + kw.len();
            spans.push((start, end));
            search_from = end;
        }
    }
    let lower: String = text
        .chars()
        .map(|c| {
            if c.is_ascii() {
                c.to_ascii_lowercase()
            } else {
                c
            }
        })
        .collect();
    for kw in ASCII_OTP_KEYWORDS {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(kw) {
            let start = search_from + rel;
            let end = start + kw.len();
            let left_ok = start == 0 || !lower.as_bytes()[start - 1].is_ascii_alphanumeric();
            let right_ok = end == lower.len()
                || kw.ends_with(':')
                || !lower.as_bytes()[end].is_ascii_alphanumeric();
            if left_ok && right_ok {
                spans.push((start, end));
            }
            search_from = end;
        }
    }
    spans
}

fn candidate_boundaries_valid(text: &str, start: usize, end: usize) -> bool {
    let before = &text[..start];
    let after = &text[end..];

    // Reject decimals, thousands separators, and hyphenated numbers like phone/date
    // (still allowing letter-dash prefixes such as Google's "G-123456").
    if let Some(prev) = before.chars().next_back() {
        if matches!(prev, '.' | ',') {
            return false;
        }
        if prev == '-' {
            let before_dash = &before[..before.len() - 1];
            if before_dash
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_digit())
            {
                return false;
            }
        }
    }
    if let Some(next) = after.chars().next()
        && matches!(next, '.' | '-')
        && after[next.len_utf8()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    {
        return false;
    }

    let trimmed_before = before.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, ':' | '：' | '*' | '为' | '為' | '是')
    });
    if NON_CODE_PREFIXES
        .iter()
        .any(|prefix| trimmed_before.ends_with(prefix))
    {
        return false;
    }

    let trimmed_after = after.trim_start();
    !NON_CODE_SUFFIXES
        .iter()
        .any(|suffix| trimmed_after.starts_with(suffix))
}

fn closest_keyword_distance(
    text: &str,
    start: usize,
    end: usize,
    keyword_spans: &[(usize, usize)],
) -> Option<(usize, usize)> {
    const MAX_KEYWORD_DISTANCE_CHARS: usize = 40;
    const AFTER_KEYWORD_BONUS: usize = 3;

    let mut best: Option<(usize, usize)> = None;
    for &(kw_start, kw_end) in keyword_spans {
        let (raw_dist, after) = if start >= kw_end {
            (text[kw_end..start].chars().count(), true)
        } else if end <= kw_start {
            (text[end..kw_start].chars().count(), false)
        } else {
            continue;
        };
        if raw_dist > MAX_KEYWORD_DISTANCE_CHARS {
            continue;
        }
        let effective = if after {
            raw_dist.saturating_sub(AFTER_KEYWORD_BONUS)
        } else {
            raw_dist
        };
        if best.is_none_or(|(best_eff, best_raw)| (effective, raw_dist) < (best_eff, best_raw)) {
            best = Some((effective, raw_dist));
        }
    }
    best
}

/// One per-package result returned inside `sub_callback` / `un_sub_callback`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSubscriptionResult {
    /// Android package name.
    pub package_name: String,
    /// Result code (`1 = success`, `-20001 = uninstalled`, `0 = fail`).
    pub result_code: i32,
    /// Optional human-readable reason from the phone.
    pub reason: String,
}

/// Decoded inbound `notifi_trans` message from the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundNotifTrans {
    /// Phone pushed a lock-screen notification (`className = "noti_post"`, `methodName = "trans"`).
    Notification(Box<PhoneNotification>),
    /// Response to a `sub` request (`className = "sub_callback"`).
    SubscribeCallback {
        /// Overall result code (`CODE_*`).
        code: i32,
        /// Per-package outcomes.
        results: Vec<AppSubscriptionResult>,
    },
    /// Response to an `un_sub` request (`className = "un_sub_callback"`).
    UnsubscribeCallback {
        /// Overall result code (`CODE_*`).
        code: i32,
        /// Per-package outcomes.
        results: Vec<AppSubscriptionResult>,
    },
    /// Response to a `query` request (`className = "query_callback"`).
    QueryCallback {
        /// Overall result code (`CODE_*`).
        code: i32,
        /// Subscribed Android package names reported by the phone.
        packages: Vec<String>,
    },
    /// Unrecognized `className` / `methodName`.
    Unknown {
        /// Raw `className`.
        class_name: String,
        /// Raw `methodName`.
        method_name: String,
    },
}

/// Raw JSON wire envelope matching `com.xiaomi.dist.notification.trans.server.MessageEntity`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MessageEntity {
    #[serde(rename = "className")]
    class_name: String,
    #[serde(rename = "methodName")]
    method_name: String,
    #[serde(default)]
    data: Map<String, Value>,
}

/// Encodes a `sub` request (`className = "noti_trans"`, `methodName = "sub"`).
#[must_use]
pub fn encode_subscribe_request(packages: &[String]) -> Vec<u8> {
    encode_app_list_request("sub", packages)
}

/// Encodes an `un_sub` request (`className = "noti_trans"`, `methodName = "un_sub"`).
#[must_use]
pub fn encode_unsubscribe_request(packages: &[String]) -> Vec<u8> {
    encode_app_list_request("un_sub", packages)
}

/// Encodes a `query` request (`className = "noti_trans"`, `methodName = "query"`).
#[must_use]
pub fn encode_query_request() -> Vec<u8> {
    let entity = MessageEntity {
        class_name: CLASS_NOTI_TRANS.to_owned(),
        method_name: "query".to_owned(),
        data: Map::new(),
    };
    serde_json::to_vec(&entity).unwrap_or_default()
}

/// Encodes a `handle` request (`className = "noti_trans"`, `methodName = "handle"`)
/// asking the phone to open the notification's `PendingIntent`.
#[must_use]
pub fn encode_handle_request(msg: &PhoneNotification) -> Vec<u8> {
    let mut data = Map::new();
    if let Ok(val) = serde_json::to_value(msg) {
        data.insert("message".to_owned(), val);
    }
    let entity = MessageEntity {
        class_name: CLASS_NOTI_TRANS.to_owned(),
        method_name: "handle".to_owned(),
        data,
    };
    serde_json::to_vec(&entity).unwrap_or_default()
}

/// Encodes a `noti_post` / `trans` notification push (used in tests and loopback mocks).
#[must_use]
pub fn encode_notification_post(msg: &PhoneNotification) -> Vec<u8> {
    let mut data = Map::new();
    if let Ok(val) = serde_json::to_value(msg) {
        data.insert("message".to_owned(), val);
    }
    let entity = MessageEntity {
        class_name: CLASS_NOTI_POST.to_owned(),
        method_name: "trans".to_owned(),
        data,
    };
    serde_json::to_vec(&entity).unwrap_or_default()
}

fn encode_app_list_request(method: &str, packages: &[String]) -> Vec<u8> {
    let apps = packages
        .iter()
        .map(|name| serde_json::json!({"packageName":name}))
        .collect();
    let mut data = Map::new();
    data.insert("app_list".to_owned(), Value::Array(apps));
    let entity = MessageEntity {
        class_name: CLASS_NOTI_TRANS.to_owned(),
        method_name: method.to_owned(),
        data,
    };
    serde_json::to_vec(&entity).unwrap_or_default()
}

fn extract_i32(map: &Map<String, Value>, key: &str, default: i32) -> i32 {
    map.get(key)
        .and_then(|v| {
            v.as_i64().and_then(|n| i32::try_from(n).ok()).or_else(|| {
                #[allow(clippy::cast_possible_truncation)]
                v.as_f64().map(|f| f as i32)
            })
        })
        .unwrap_or(default)
}

fn parse_subscription_results(data: &Map<String, Value>) -> Vec<AppSubscriptionResult> {
    let Some(items) = data.get("result").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let package_name = obj
            .get("appInfo")
            .and_then(Value::as_object)
            .and_then(|a| a.get("packageName"))
            .and_then(Value::as_str)
            .or_else(|| obj.get("packageName").and_then(Value::as_str))
            .unwrap_or_default()
            .to_owned();
        if package_name.is_empty() {
            continue;
        }
        let result_code = extract_i32(obj, "resultCode", CODE_FAIL);
        let reason = obj
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        out.push(AppSubscriptionResult {
            package_name,
            result_code,
            reason,
        });
    }
    out
}

/// Decodes a UTF-8 JSON `MessageEntity` received on topic `"notifi_trans"`.
pub fn decode_inbound(extend_bytes: &[u8]) -> Result<InboundNotifTrans, serde_json::Error> {
    let entity: MessageEntity = serde_json::from_slice(extend_bytes)?;
    match entity.class_name.as_str() {
        CLASS_NOTI_POST if entity.method_name == "trans" => {
            let msg_val = entity
                .data
                .get("message")
                .cloned()
                .unwrap_or(Value::Object(Map::new()));
            let msg: PhoneNotification = serde_json::from_value(msg_val)?;
            Ok(InboundNotifTrans::Notification(Box::new(msg)))
        }
        CLASS_SUB_CALLBACK => Ok(InboundNotifTrans::SubscribeCallback {
            code: extract_i32(&entity.data, "code", CODE_FAIL),
            results: parse_subscription_results(&entity.data),
        }),
        CLASS_UN_SUB_CALLBACK => Ok(InboundNotifTrans::UnsubscribeCallback {
            code: extract_i32(&entity.data, "code", CODE_FAIL),
            results: parse_subscription_results(&entity.data),
        }),
        CLASS_QUERY_CALLBACK => {
            let code = extract_i32(&entity.data, "code", CODE_FAIL);
            let packages = entity
                .data
                .get("result")
                .or_else(|| entity.data.get("app_list"))
                .and_then(Value::as_array)
                .map_or_default(|arr| {
                    arr.iter()
                        .filter_map(|v| {
                            v.as_str().or_else(|| {
                                v.as_object().and_then(|o| {
                                    o.get("packageName").and_then(Value::as_str).or_else(|| {
                                        o.get("appInfo")
                                            .and_then(Value::as_object)
                                            .and_then(|a| a.get("packageName"))
                                            .and_then(Value::as_str)
                                    })
                                })
                            })
                        })
                        .map(str::trim)
                        .filter(|pkg| !pkg.is_empty())
                        .map(str::to_owned)
                        .collect()
                });
            Ok(InboundNotifTrans::QueryCallback { code, packages })
        }
        _ => Ok(InboundNotifTrans::Unknown {
            class_name: entity.class_name,
            method_name: entity.method_name,
        }),
    }
}

/// Cross-platform lifecycle state of notification sync with the active peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum NotificationSyncState {
    /// Feature turned off by the user.
    Disabled,
    /// Waiting for a same-account `00150323` mesh session to synchronize.
    WaitingMesh,
    /// Subscription request has been sent; waiting for phone reply.
    Subscribing,
    /// Phone prompted the user for notification-sync permission (`code = -2`).
    AwaitingPhonePermission,
    /// Phone's interconnectivity or per-device notification switch is off (`code = -1`).
    SwitchOff,
    /// Actively subscribed and receiving lock-screen notifications.
    Active {
        /// Number of installed phone apps currently subscribed.
        subscribed_count: usize,
    },
    /// Subscription failed with a descriptive message.
    Error {
        /// Human-readable error message.
        message: String,
    },
}

impl NotificationSyncState {
    /// Applies a `sub_callback` response to compute the next state.
    #[must_use]
    pub fn on_subscribe_callback(code: i32, results: &[AppSubscriptionResult]) -> Self {
        match code {
            CODE_SUCCESS => {
                let subscribed_count = results
                    .iter()
                    .filter(|r| r.result_code == APP_RESULT_SUCCESS)
                    .count();
                Self::Active { subscribed_count }
            }
            CODE_NO_PERMISSION => Self::AwaitingPhonePermission,
            CODE_SWITCH_OFF => Self::SwitchOff,
            other => Self::Error {
                message: format!("手机拒绝了通知订阅 (code {other})"),
            },
        }
    }
}

/// Bounded deduplicator preventing identical notifications from popping twice
/// when the phone retries or updates metadata without changing text.
#[derive(Debug, Default)]
pub struct NotificationDeduplicator {
    recent: VecDeque<(String, u64)>,
}

impl NotificationDeduplicator {
    const MAX_ENTRIES: usize = 64;
    const WINDOW_MS: u64 = 10_000;

    /// Returns `true` if `notif` should be presented (not a recent duplicate),
    /// recording its fingerprint at `now_ms`.
    pub fn accept(&mut self, notif: &PhoneNotification, now_ms: u64) -> bool {
        if !notif.is_displayable() {
            return false;
        }
        while let Some((_, ts)) = self.recent.front() {
            if now_ms.saturating_sub(*ts) > Self::WINDOW_MS {
                self.recent.pop_front();
            } else {
                break;
            }
        }
        let key = format!(
            "{}|{}|{}|{}|{}",
            notif.sender_device_id,
            notif.package_name,
            notif.notification_key,
            notif.title,
            notif.content
        );
        if self.recent.iter().any(|(seen, _)| seen == &key) {
            return false;
        }
        if self.recent.len() >= Self::MAX_ENTRIES {
            self.recent.pop_front();
        }
        self.recent.push_back((key, now_ms));
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sources_preserve_all_none_or_fixed_selection() {
        let mut sources = super::NotificationSources::default();
        assert!(sources.includes("ABCD") && !sources.is_empty());
        sources.0 = Some(std::collections::BTreeMap::new());
        assert!(sources.is_empty() && !sources.includes("ABCD"));
        sources
            .0
            .as_mut()
            .unwrap()
            .insert("ABCD".into(), "Phone".into());
        let json = serde_json::to_string(&sources).unwrap();
        let restored: super::NotificationSources = serde_json::from_str(&json).unwrap();
        assert!(restored.includes("abcd") && !restored.includes("ffff"));
    }

    use super::*;

    #[test]
    fn subscribe_request_matches_milink_message_entity_schema() {
        let apps = ["org.example.chat".to_owned()];
        for bytes in [
            encode_subscribe_request(&apps),
            encode_unsubscribe_request(&apps),
        ] {
            let parsed: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(parsed["className"], "noti_trans");
            assert_eq!(
                parsed["data"]["app_list"],
                serde_json::json!([{"packageName":"org.example.chat"}])
            );
        }
    }

    #[test]
    fn missing_package_still_displays_text() {
        let InboundNotifTrans::Notification(msg) = decode_inbound(br#"{"className":"noti_post","methodName":"trans","data":{"message":{"content":"hello"}}}"#).unwrap() else {panic!()};
        assert!(msg.is_displayable());
        assert_eq!(msg.package_name, "");
    }

    #[test]
    fn decodes_notification_post_and_app_display_name() {
        let json = br#"{
            "className": "noti_post",
            "methodName": "trans",
            "data": {
                "message": {
                    "messageNumber": 42,
                    "senderDeviceId": "9160C327",
                    "targetDeviceId": "275DF45D",
                    "packageName": "com.tencent.mm",
                    "notificationId": 100,
                    "deviceName": "Xiaomi 16",
                    "notificationKey": "0|com.tencent.mm|100|null|10200",
                    "category": "msg",
                    "title": "Alice",
                    "content": "Hello from lockscreen",
                    "timestamp": 1797152165181
                }
            }
        }"#;
        let decoded = decode_inbound(json).unwrap();
        let InboundNotifTrans::Notification(msg) = decoded else {
            panic!("expected Notification, got {decoded:?}");
        };
        assert_eq!(msg.message_number, 42);
        assert_eq!(msg.package_name, "com.tencent.mm");
        assert_eq!(msg.app_display_name(), "微信");
        assert_eq!(msg.title, "Alice");
        assert_eq!(msg.content, "Hello from lockscreen");
        assert!(msg.is_displayable());
    }

    #[test]
    fn device_profiles_separate_defaults_empty_and_custom_and_survive_reload() {
        use super::{NotificationProfiles, NotificationSubscriptionConfig, PhoneAppSelection};
        let defaults = NotificationSubscriptionConfig {
            include_recent_apps: true,
            ..Default::default()
        };
        let mut rules = NotificationProfiles::default();
        let app = defaults.apps[0].clone();
        rules.0.insert(
            "AA".into(),
            PhoneAppSelection {
                device_name: "A".into(),
                apps: vec![app.clone()],
            },
        );
        rules.0.insert(
            "BB".into(),
            PhoneAppSelection {
                device_name: "B".into(),
                apps: vec![],
            },
        );
        let rules: NotificationProfiles =
            serde_json::from_str(&serde_json::to_string(&rules).unwrap()).unwrap();
        assert_eq!(
            rules.config_for("aa", &defaults).enabled_packages(),
            std::slice::from_ref(&app.package)
        );
        assert!(!rules.config_for("AA", &defaults).include_recent_apps);
        assert_eq!(
            rules.config_for("bb", &defaults).enabled_packages(),
            Vec::<String>::new()
        );
        assert!(!rules.permits("BB", &app.package));
        assert!(rules.permits("aa", &app.package));
        assert!(!rules.permits("AA", &defaults.apps[1].package));
        assert_eq!(*rules.config_for("CC", &defaults), defaults);
    }

    #[test]
    fn default_config_json_round_trips_and_supports_shorthand_formats() {
        let defaults = NotificationSubscriptionConfig::default();
        assert!(defaults.auto_copy_verify_code);
        assert!(!defaults.include_recent_apps);
        let pkgs = defaults.enabled_packages();
        assert!(pkgs.contains(&"com.android.mms".to_owned()));
        assert!(pkgs.contains(&"com.tencent.mm".to_owned()));
        assert!(pkgs.contains(&"com.sdu.didi.psnger".to_owned()));
        assert!(pkgs.contains(&"com.cainiao.wireless".to_owned()));

        let pretty = defaults.to_pretty_json();
        let reparsed = NotificationSubscriptionConfig::from_json_str(&pretty).unwrap();
        assert_eq!(reparsed, defaults);

        // Mixed object + bare string + disabled + invalid entries.
        let mixed = r#"{
            "auto_copy_verify_code": false,
            "include_recent_apps": true,
            "apps": [
                { "package": "com.tencent.mm", "name": "我的微信", "enabled": true },
                { "package": "com.tencent.mobileqq", "enabled": false },
                "com.example.custom",
                "com.tencent.mm",
                "bad package!"
            ]
        }"#;
        let parsed = NotificationSubscriptionConfig::from_json_str(mixed).unwrap();
        assert!(!parsed.auto_copy_verify_code);
        assert!(parsed.include_recent_apps);
        assert_eq!(
            parsed.enabled_packages(),
            vec!["com.tencent.mm".to_owned(), "com.example.custom".to_owned()]
        );
        assert_eq!(parsed.display_name_for("com.tencent.mm"), "我的微信");
        assert_eq!(parsed.display_name_for("com.tencent.mobileqq"), "QQ");
        assert_eq!(
            parsed.display_name_for("com.example.custom"),
            "com.example.custom"
        );

        // Bare JSON array shorthand.
        let bare = r#"["com.android.mms", "com.tencent.mm"]"#;
        let from_array = NotificationSubscriptionConfig::from_json_str(bare).unwrap();
        assert!(from_array.auto_copy_verify_code);
        assert!(!from_array.include_recent_apps);
        assert_eq!(
            from_array.enabled_packages(),
            vec!["com.android.mms".to_owned(), "com.tencent.mm".to_owned()]
        );
    }

    #[test]
    fn load_or_init_creates_default_file_and_reads_user_edits() {
        let dir = std::env::temp_dir().join(format!("mcl-notif-cfg-{}", std::process::id()));
        let path = dir.join("notification-apps.json");
        let _ = std::fs::remove_dir_all(&dir);

        let initial = load_or_init_config(&path).unwrap();
        assert!(path.exists());
        assert_eq!(initial, NotificationSubscriptionConfig::default());

        std::fs::write(
            &path,
            r#"{"apps":[{"package":"com.android.mms","name":"短信"},{"package":"com.tencent.mm","enabled":false}]}"#,
        )
        .unwrap();
        let edited = load_or_init_config(&path).unwrap();
        assert_eq!(
            edited.enabled_packages(),
            vec!["com.android.mms".to_owned()]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sms_verify_code_extraction_handles_real_messages_and_avoids_false_positives() {
        let cases = [
            (
                "【支付宝】",
                "您的验证码是123456，5分钟内有效。",
                Some("123456"),
            ),
            (
                "美团",
                "验证码：849201（10分钟内有效），请勿泄露。",
                Some("849201"),
            ),
            (
                "腾讯科技",
                "482910（登录验证码），请勿向他人泄露。",
                Some("482910"),
            ),
            (
                "招商银行",
                "您尾号8888的信用卡正在消费1000元，动态码为 654321，客服热线95555。",
                Some("654321"),
            ),
            ("中国移动", "短信随机码：9012，切勿告知他人。", Some("9012")),
            (
                "Apple",
                "Your Apple Account verification code is: 382914. Do not share it.",
                Some("382914"),
            ),
            (
                "Google",
                "G-739201 is your Google verification code.",
                Some("739201"),
            ),
            ("Service", "Your OTP is 492817.", Some("492817")),
            (
                "菜鸟驿站",
                "您的快递已到达菜鸟驿站，取件码 12-3-4567。",
                None,
            ),
            (
                "招商银行",
                "您尾号8888账户支出1200.00元，余额5000元。",
                None,
            ),
            ("10086", "您2026年12月话费账单已出，本月消费128元。", None),
        ];

        for (title, content, expected) in cases {
            assert_eq!(
                extract_sms_verify_code(title, content).as_deref(),
                expected,
                "failed for title={title:?} content={content:?}"
            );
        }

        // Non-SMS app only returns verify code when phone explicitly populates verifyCode.
        let mut wechat = PhoneNotification {
            message_number: 1,
            sender_device_id: "9160C327".into(),
            target_device_id: "275DF45D".into(),
            package_name: "com.tencent.mm".into(),
            notification_id: 1,
            device_name: "Xiaomi 16".into(),
            notification_key: "k1".into(),
            category: Some("msg".into()),
            title: "Alice".into(),
            content: "验证码是123456".into(),
            timestamp: 1000,
            verify_code: None,
            focus_param: None,
        };
        assert_eq!(wechat.extract_verify_code(), None);
        wechat.verify_code = Some(" 654321 ".into());
        assert_eq!(wechat.extract_verify_code().as_deref(), Some("654321"));

        // SMS package falls back to text extraction when verifyCode is absent.
        let sms = PhoneNotification {
            package_name: "com.android.mms".into(),
            title: "【阿里云】".into(),
            content: "您的登录验证码为 778899，5分钟内有效。".into(),
            verify_code: None,
            ..wechat
        };
        assert_eq!(sms.extract_verify_code().as_deref(), Some("778899"));
    }

    #[test]
    fn decodes_subscribe_callback_with_gson_double_code() {
        // Gson serializes boxed Integers inside Map<String, Object> as numbers
        // (often floats like 1.0 or -2.0 on round-trip).
        let json = br#"{
            "className": "sub_callback",
            "methodName": "sub_callback",
            "data": {
                "code": 1.0,
                "result": [
                    {"appInfo": {"packageName": "com.tencent.mm"}, "resultCode": 1.0, "reason": ""},
                    {"appInfo": {"packageName": "com.example.missing"}, "resultCode": -20001.0, "reason": "Application has been uninstalled"}
                ]
            }
        }"#;
        let decoded = decode_inbound(json).unwrap();
        let InboundNotifTrans::SubscribeCallback { code, results } = decoded else {
            panic!("expected SubscribeCallback");
        };
        assert_eq!(code, CODE_SUCCESS);
        assert_eq!(results.len(), 2);
        assert_eq!(
            NotificationSyncState::on_subscribe_callback(code, &results),
            NotificationSyncState::Active {
                subscribed_count: 1
            }
        );
    }

    #[test]
    fn deduplicator_drops_repeats_within_window_and_allows_after() {
        let mut dedup = NotificationDeduplicator::default();
        let notif = PhoneNotification {
            message_number: 1,
            sender_device_id: "9160C327".into(),
            target_device_id: "275DF45D".into(),
            package_name: "com.tencent.mm".into(),
            notification_id: 1,
            device_name: "Xiaomi 16".into(),
            notification_key: "k1".into(),
            category: Some("msg".into()),
            title: "Bob".into(),
            content: "ping".into(),
            timestamp: 1000,
            verify_code: None,
            focus_param: None,
        };
        assert!(dedup.accept(&notif, 1000));
        assert!(!dedup.accept(&notif, 5000));
        assert!(dedup.accept(&notif, 12_000));
    }

    #[test]
    fn allowlist_and_stale_reconciliation_filter_unlisted_packages() {
        let cfg = NotificationSubscriptionConfig::from_json_str(
            r#"{
                "include_recent_apps": false,
                "apps": [
                    { "package": "com.tencent.mm", "enabled": true },
                    { "package": "com.tencent.mobileqq", "enabled": false }
                ]
            }"#,
        )
        .unwrap();

        // Fallback to config before active_packages is populated.
        assert!(is_package_allowed("com.tencent.mm", &[], &cfg));
        assert!(!is_package_allowed("com.tencent.mobileqq", &[], &cfg));
        assert!(!is_package_allowed("com.omarea.vtools", &[], &cfg));
        assert!(!is_package_allowed("", &[], &cfg));

        // Active packages govern filtering (including merged recent apps when enabled).
        let active = vec!["com.tencent.mm".to_owned(), "com.example.recent".to_owned()];
        assert!(is_package_allowed("com.tencent.mm", &active, &cfg));
        assert!(is_package_allowed("com.example.recent", &active, &cfg));
        assert!(!is_package_allowed("com.omarea.vtools", &active, &cfg));

        // Stale reconciliation computes remote - desired, deduplicated and validated.
        let remote = vec![
            "com.tencent.mm".to_owned(),
            "com.omarea.vtools".to_owned(),
            "com.omarea.vtools".to_owned(),
            "com.tencent.mobileqq".to_owned(),
            "bad pkg!".to_owned(),
        ];
        assert_eq!(
            stale_subscribed_packages(&remote, &active),
            vec![
                "com.omarea.vtools".to_owned(),
                "com.tencent.mobileqq".to_owned(),
            ]
        );
    }

    #[test]
    fn decodes_query_callback_across_wire_shapes() {
        let wrapped = br#"{
            "className": "query_callback",
            "methodName": "query_callback",
            "data": {
                "code": 1.0,
                "result": [
                    {"packageName": "com.tencent.mm"},
                    {"appInfo": {"packageName": "com.omarea.vtools"}},
                    "com.android.mms"
                ]
            }
        }"#;
        let InboundNotifTrans::QueryCallback { code, packages } = decode_inbound(wrapped).unwrap()
        else {
            panic!("expected QueryCallback");
        };
        assert_eq!(code, CODE_SUCCESS);
        assert_eq!(
            packages,
            vec![
                "com.tencent.mm".to_owned(),
                "com.omarea.vtools".to_owned(),
                "com.android.mms".to_owned(),
            ]
        );

        let app_list = br#"{
            "className": "query_callback",
            "methodName": "query_callback",
            "data": {
                "code": 1,
                "app_list": [{"packageName": "com.omarea.vtools"}]
            }
        }"#;
        let InboundNotifTrans::QueryCallback { code, packages } = decode_inbound(app_list).unwrap()
        else {
            panic!("expected QueryCallback");
        };
        assert_eq!(code, CODE_SUCCESS);
        assert_eq!(packages, vec!["com.omarea.vtools".to_owned()]);
    }
}
