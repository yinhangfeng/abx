//! agent-browser / Playwright storageState 兼容的 cookie 模型，以及 sidecar 行到 state 的纯映射。

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::DomainRules;

/// 默认保留的最多 cookie 条数。
pub const DEFAULT_MAX_COOKIES: usize = 3000;

/// Chrome 1601 纪元到 Unix 纪元的秒差。
pub const CHROME_EPOCH_OFFSET_SECS: i128 = 11_644_473_600;

/// storageState 中的单条 cookie（字段与 agent-browser `state save` 输出对齐）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateCookie {
    /// Cookie 名称。
    pub name: String,
    /// Cookie 值。
    pub value: String,
    /// 以点开头的域表示 domain cookie，否则是 host-only cookie。
    pub domain: String,
    /// Cookie 路径。
    pub path: String,
    /// Unix 秒过期时间；session cookie 为 -1。
    pub expires: i64,
    /// 名称 + 值的字节长度（与 Chrome 的 size 字段口径一致）。
    pub size: u64,
    /// 是否 `HttpOnly`。
    pub http_only: bool,
    /// 是否 Secure。
    pub secure: bool,
    /// 是否为会话 cookie（无过期时间）。
    pub session: bool,
    /// `SameSite` 属性；未知（Chrome 的 -1）时省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_site: Option<SameSite>,
}

/// Cookie 的 `SameSite` 属性。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SameSite {
    /// `SameSite=Strict`。
    Strict,
    /// `SameSite=Lax`。
    Lax,
    /// `SameSite=None`（要求 Secure，否则会被降级为 `Lax`）。
    None,
}

/// 完整的 storageState 文档；`origins` 目前始终为空数组（只同步 cookie）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserState {
    /// 同步得到的 cookie 列表。
    pub cookies: Vec<StateCookie>,
    /// localStorage 等来源；v1 不填充（始终为 `[]`）。
    pub origins: Vec<serde_json::Value>,
}

/// 生成 state 时的可预期错误。
#[derive(Debug, Error)]
pub enum StateError {
    /// JSON 序列化失败。
    #[error("无法序列化 state: {0}")]
    Serialize(#[from] serde_json::Error),
}

impl BrowserState {
    /// 序列化为 storageState JSON 字符串。
    ///
    /// # Errors
    ///
    /// 序列化失败时返回 [`StateError::Serialize`]。
    pub fn to_json(&self) -> Result<String, StateError> {
        Ok(serde_json::to_string(self)?)
    }
}

/// agentcookie sidecar `cookies` 表的一行。
///
/// `expires_utc` / `last_access_utc` 是 Chrome 1601 纪元的微秒大整数
/// （如 `13476619201693726`），用字符串承载以避免 SQLite `i64` 溢出。
#[expect(clippy::struct_excessive_bools, reason = "直接映射 sidecar cookies 表的多列布尔标志")]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SidecarRow {
    /// `host_key`：cookie 所属 host（domain cookie 以 `.` 开头）。
    pub host_key: String,
    /// Cookie 名称。
    pub name: String,
    /// Cookie 值（明文）。
    pub value: String,
    /// Cookie 路径。
    pub path: String,
    /// `expires_utc` 原始十进制文本。
    pub expires_utc: Option<String>,
    /// `last_access_utc` 原始十进制文本。
    pub last_access_utc: Option<String>,
    /// 是否 Secure。
    pub is_secure: bool,
    /// 是否 `HttpOnly`。
    pub is_httponly: bool,
    /// 是否带过期时间。
    pub has_expires: bool,
    /// 是否持久化 cookie。
    pub is_persistent: bool,
    /// `samesite`：-1 未知、0 None、1 Lax、2 Strict。
    pub samesite: i64,
}

/// 单行被跳过的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowSkip {
    /// `name` 或 `host_key` 为空。
    EmptyNameOrHost,
    /// `value` 以 `agc1:` 开头（agentcookie sealed，无法明文使用）。
    Sealed,
    /// 已过期或时间戳无法解析。
    Expired,
}

/// 生成 state 时的选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateBuildOptions {
    /// 最多保留的 cookie 条数（超出时丢弃最久未用的）。
    pub max_cookies: usize,
    /// 域过滤规则。
    pub rules: DomainRules,
}

impl Default for StateBuildOptions {
    fn default() -> Self {
        Self { max_cookies: DEFAULT_MAX_COOKIES, rules: DomainRules::default() }
    }
}

/// 生成 state 的统计信息（`--json` 输出中的 `stats`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct StateBuildStats {
    /// sidecar 总行数。
    pub total: usize,
    /// 最终保留的条数。
    pub kept: usize,
    /// 因过期（或过期时间无法解析）跳过的条数。
    pub expired: usize,
    /// 因 `agc1:` sealed 跳过的条数。
    pub sealed_skipped: usize,
    /// 因超过 `max_cookies` 上限被丢弃的条数。
    pub dropped_by_cap: usize,
    /// 生成出的 state JSON 字节数。
    pub bytes: usize,
}

/// Chrome 1601 纪元微秒 → Unix 秒（整数向下取整）。
#[must_use]
pub fn chrome_micros_to_unix_secs(micros: i128) -> i128 {
    micros.div_euclid(1_000_000) - CHROME_EPOCH_OFFSET_SECS
}

fn parse_big_int(raw: Option<&str>) -> Option<i128> {
    raw.map(str::trim).filter(|s| !s.is_empty()).and_then(|s| s.parse::<i128>().ok())
}

/// 把一行 sidecar 记录映射为 storageState cookie。
///
/// 规则：
/// - 空 `name` / 空 `host_key`、`value` 以 `agc1:` 开头、已过期都跳过；
/// - `has_expires` 或 `is_persistent` 才算持久 cookie（换算 Unix 秒），否则为 session cookie
///   （`expires = -1`、`session = true`）；需要过期时间却无法解析时间戳时按过期处理；
/// - `samesite`：-1 省略、0 None、1 Lax、2 Strict；`None` 且非 Secure 降级为 `Lax`；
/// - `size` = `name` 与 `value` 的字节长度之和。
///
/// # Errors
///
/// 该行应被跳过时返回对应的 [`RowSkip`]。
pub fn row_to_state_cookie(row: &SidecarRow, now_unix_secs: i64) -> Result<StateCookie, RowSkip> {
    if row.name.is_empty() || row.host_key.is_empty() {
        return Err(RowSkip::EmptyNameOrHost);
    }
    if row.value.starts_with("agc1:") {
        return Err(RowSkip::Sealed);
    }
    let persistent = row.has_expires || row.is_persistent;
    let (expires, session) = if persistent {
        let Some(micros) = parse_big_int(row.expires_utc.as_deref()) else {
            return Err(RowSkip::Expired);
        };
        let unix = chrome_micros_to_unix_secs(micros);
        if unix <= i128::from(now_unix_secs) {
            return Err(RowSkip::Expired);
        }
        let expires = i64::try_from(unix).unwrap_or(i64::MAX);
        (expires, false)
    } else {
        (-1, true)
    };
    let same_site = match row.samesite {
        -1 => None,
        0 => Some(SameSite::None),
        1 => Some(SameSite::Lax),
        2 => Some(SameSite::Strict),
        _ => None,
    }
    .map(|s| if s == SameSite::None && !row.is_secure { SameSite::Lax } else { s });
    let size = u64::try_from(row.name.len().saturating_add(row.value.len())).unwrap_or(u64::MAX);
    Ok(StateCookie {
        name: row.name.clone(),
        value: row.value.clone(),
        domain: row.host_key.clone(),
        path: if row.path.is_empty() { "/".to_string() } else { row.path.clone() },
        expires,
        size,
        http_only: row.is_httponly,
        secure: row.is_secure,
        session,
        same_site,
    })
}

/// 从 sidecar 行批量生成 storageState 与统计信息。
///
/// 先按域规则过滤，再做逐行映射；最后按 `last_access_utc` 升序排序，
/// 超过 `max_cookies` 时丢弃最久未用的（排在前面的）。
#[must_use]
pub fn build_state(
    rows: &[SidecarRow],
    now_unix_secs: i64,
    options: &StateBuildOptions,
) -> (BrowserState, StateBuildStats) {
    let mut stats = StateBuildStats { total: rows.len(), ..StateBuildStats::default() };
    let mut kept: Vec<(i128, StateCookie)> = Vec::new();
    for row in rows {
        if !options.rules.allows(&row.host_key) {
            continue;
        }
        match row_to_state_cookie(row, now_unix_secs) {
            Ok(mapped) => {
                let last_access = parse_big_int(row.last_access_utc.as_deref()).unwrap_or(0);
                kept.push((last_access, mapped));
            }
            Err(RowSkip::Expired) => stats.expired += 1,
            Err(RowSkip::Sealed) => stats.sealed_skipped += 1,
            Err(RowSkip::EmptyNameOrHost) => {}
        }
    }
    kept.sort_by_key(|(last_access, _)| *last_access);
    if kept.len() > options.max_cookies {
        let drop_count = kept.len() - options.max_cookies;
        stats.dropped_by_cap = drop_count;
        kept.drain(..drop_count);
    }
    let cookies: Vec<StateCookie> = kept.into_iter().map(|(_, cookie)| cookie).collect();
    stats.kept = cookies.len();
    let browser_state = BrowserState { cookies, origins: Vec::new() };
    stats.bytes = browser_state.to_json().map_or(0, |json| json.len());
    (browser_state, stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cookie() -> StateCookie {
        StateCookie {
            name: "sid".into(),
            value: "abc".into(),
            domain: ".example.com".into(),
            path: "/".into(),
            expires: 2_000_000_000,
            size: 6,
            http_only: true,
            secure: true,
            session: false,
            same_site: Some(SameSite::Lax),
        }
    }

    fn base_row() -> SidecarRow {
        SidecarRow {
            host_key: ".example.com".into(),
            name: "sid".into(),
            value: "abc".into(),
            path: "/".into(),
            expires_utc: Some("13476619201693726".into()),
            last_access_utc: Some("13476619201693726".into()),
            is_secure: true,
            is_httponly: true,
            has_expires: true,
            is_persistent: true,
            samesite: 1,
        }
    }

    /// 取一个相对 `now` 偏移 `delta_secs` 的 Chrome 微秒时间戳。
    fn micros_at(now: i64, delta_secs: i64) -> String {
        let unix = i128::from(now) + i128::from(delta_secs);
        let micros = (unix + CHROME_EPOCH_OFFSET_SECS) * 1_000_000;
        micros.to_string()
    }

    #[test]
    fn serializes_cookie_fields_as_camel_case() {
        let state = BrowserState { cookies: vec![sample_cookie()], origins: Vec::new() };
        let json = state.to_json().unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["cookies"][0]["httpOnly"], true);
        assert_eq!(parsed["cookies"][0]["sameSite"], "Lax");
        assert_eq!(parsed["origins"], serde_json::json!([]));
    }

    #[test]
    fn omits_unknown_same_site() {
        let cookie = StateCookie {
            name: "a".into(),
            value: "b".into(),
            domain: "example.com".into(),
            path: "/".into(),
            expires: -1,
            size: 2,
            http_only: false,
            secure: false,
            session: true,
            same_site: None,
        };
        let json = serde_json::to_value(cookie).unwrap();
        assert!(json.get("sameSite").is_none());
        assert_eq!(json["session"], true);
    }

    #[test]
    fn converts_chrome_micros_floor() {
        // 13476619201693726 µs → 13476619201 秒 → 减去 11644473600 = 1832145601
        assert_eq!(chrome_micros_to_unix_secs(13_476_619_201_693_726), 1_832_145_601);
        // 不足一秒的部分向下取整
        assert_eq!(chrome_micros_to_unix_secs(13_476_619_201_999_999), 1_832_145_601);
    }

    #[test]
    fn maps_persistent_cookie() {
        let now = 1_700_000_000;
        let row = SidecarRow {
            expires_utc: Some(micros_at(now, 3600)),
            last_access_utc: Some(micros_at(now, -10)),
            ..base_row()
        };
        let cookie = row_to_state_cookie(&row, now).unwrap();
        assert_eq!(cookie.name, "sid");
        assert_eq!(cookie.value, "abc");
        assert_eq!(cookie.domain, ".example.com");
        assert_eq!(cookie.path, "/");
        assert_eq!(cookie.expires, now + 3600);
        assert!(!cookie.session);
        assert_eq!(cookie.size, 6);
        assert!(cookie.http_only);
        assert!(cookie.secure);
        assert_eq!(cookie.same_site, Some(SameSite::Lax));
    }

    #[test]
    fn maps_session_cookie() {
        let row = SidecarRow {
            has_expires: false,
            is_persistent: false,
            expires_utc: Some("0".into()),
            ..base_row()
        };
        let cookie = row_to_state_cookie(&row, 1_700_000_000).unwrap();
        assert_eq!(cookie.expires, -1);
        assert!(cookie.session);
    }

    #[test]
    fn skips_expired_and_unparsable_rows() {
        let now = 1_700_000_000;
        let expired = SidecarRow { expires_utc: Some(micros_at(now, -1)), ..base_row() };
        assert_eq!(row_to_state_cookie(&expired, now), Err(RowSkip::Expired));

        let garbage = SidecarRow { expires_utc: Some("not-a-number".into()), ..base_row() };
        assert_eq!(row_to_state_cookie(&garbage, now), Err(RowSkip::Expired));

        let missing = SidecarRow { expires_utc: None, has_expires: true, ..base_row() };
        assert_eq!(row_to_state_cookie(&missing, now), Err(RowSkip::Expired));

        let zero = SidecarRow { expires_utc: Some("0".into()), ..base_row() };
        assert_eq!(row_to_state_cookie(&zero, now), Err(RowSkip::Expired));
    }

    #[test]
    fn skips_sealed_and_empty_rows() {
        let now = 1_700_000_000;
        let sealed = SidecarRow { value: "agc1:abcdef".into(), ..base_row() };
        assert_eq!(row_to_state_cookie(&sealed, now), Err(RowSkip::Sealed));

        let empty_name = SidecarRow { name: String::new(), ..base_row() };
        assert_eq!(row_to_state_cookie(&empty_name, now), Err(RowSkip::EmptyNameOrHost));

        let empty_host = SidecarRow { host_key: String::new(), ..base_row() };
        assert_eq!(row_to_state_cookie(&empty_host, now), Err(RowSkip::EmptyNameOrHost));
    }

    #[test]
    fn maps_same_site_values_and_downgrades_none_when_insecure() {
        let now = 1_700_000_000;
        let row_with = |samesite: i64, secure: bool| SidecarRow {
            samesite,
            is_secure: secure,
            expires_utc: Some(micros_at(now, 60)),
            ..base_row()
        };
        assert_eq!(row_to_state_cookie(&row_with(-1, true), now).unwrap().same_site, None);
        assert_eq!(
            row_to_state_cookie(&row_with(0, true), now).unwrap().same_site,
            Some(SameSite::None)
        );
        assert_eq!(
            row_to_state_cookie(&row_with(0, false), now).unwrap().same_site,
            Some(SameSite::Lax)
        );
        assert_eq!(
            row_to_state_cookie(&row_with(1, false), now).unwrap().same_site,
            Some(SameSite::Lax)
        );
        assert_eq!(
            row_to_state_cookie(&row_with(2, true), now).unwrap().same_site,
            Some(SameSite::Strict)
        );
        assert_eq!(row_to_state_cookie(&row_with(7, true), now).unwrap().same_site, None);
    }

    #[test]
    fn preserves_host_only_and_prefixed_cookie_fields() {
        let now = 1_700_000_000;
        for host_key in ["example.com", ".example.com"] {
            let row = SidecarRow {
                host_key: host_key.into(),
                name: "__Host-sid".into(),
                path: "/app".into(),
                expires_utc: Some(micros_at(now, 60)),
                ..base_row()
            };
            let cookie = row_to_state_cookie(&row, now).unwrap();
            assert_eq!(cookie.domain, host_key);
            assert_eq!(cookie.name, "__Host-sid");
            assert_eq!(cookie.path, "/app");
        }
        // 空 path 归一到 "/"
        let row =
            SidecarRow { path: String::new(), expires_utc: Some(micros_at(now, 60)), ..base_row() };
        assert_eq!(row_to_state_cookie(&row, now).unwrap().path, "/");
    }

    #[test]
    fn build_state_counts_and_filters() {
        let now = 1_700_000_000;
        let ok1 = SidecarRow {
            name: "a".into(),
            last_access_utc: Some(micros_at(now, -30)),
            expires_utc: Some(micros_at(now, 3600)),
            ..base_row()
        };
        let ok2 = SidecarRow {
            name: "b".into(),
            host_key: "other.org".into(),
            last_access_utc: Some(micros_at(now, -5)),
            expires_utc: Some(micros_at(now, 3600)),
            ..base_row()
        };
        let expired =
            SidecarRow { name: "c".into(), expires_utc: Some(micros_at(now, -10)), ..base_row() };
        let sealed = SidecarRow { name: "d".into(), value: "agc1:zzz".into(), ..base_row() };
        let empty = SidecarRow { name: String::new(), ..base_row() };
        let blocked = SidecarRow {
            name: "e".into(),
            host_key: "ads.example.com".into(),
            expires_utc: Some(micros_at(now, 3600)),
            ..base_row()
        };
        let rows = vec![ok1, ok2, expired, sealed, empty, blocked];
        let options = StateBuildOptions {
            max_cookies: 3000,
            rules: DomainRules::new(
                &[".example.com".into(), "other.org".into()],
                &["ads.example.com".into()],
            )
            .unwrap(),
        };
        let (built, stats) = build_state(&rows, now, &options);
        assert_eq!(stats.total, 6);
        assert_eq!(stats.kept, 2);
        assert_eq!(stats.expired, 1);
        assert_eq!(stats.sealed_skipped, 1);
        assert_eq!(stats.dropped_by_cap, 0);
        assert!(stats.bytes > 0);
        // 按 last_access_utc 升序：先 a 后 b
        assert_eq!(built.cookies[0].name, "a");
        assert_eq!(built.cookies[1].name, "b");
        assert_eq!(built.origins.len(), 0);
    }

    #[test]
    fn build_state_drops_oldest_when_over_cap() {
        let now = 1_700_000_000;
        let rows: Vec<SidecarRow> = (0..5)
            .map(|i| SidecarRow {
                name: format!("c{i}"),
                last_access_utc: Some(micros_at(now, i64::from(i))),
                expires_utc: Some(micros_at(now, 3600)),
                ..base_row()
            })
            .collect();
        let options = StateBuildOptions { max_cookies: 3, ..StateBuildOptions::default() };
        let (built, stats) = build_state(&rows, now, &options);
        assert_eq!(stats.total, 5);
        assert_eq!(stats.kept, 3);
        assert_eq!(stats.dropped_by_cap, 2);
        let names: Vec<&str> = built.cookies.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["c2", "c3", "c4"]);
    }
}
