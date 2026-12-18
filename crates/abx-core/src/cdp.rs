//! `storageState` cookie → CDP `Storage.setCookies` 参数映射（纯函数）。

use serde::{Deserialize, Serialize};

use crate::state::{SameSite, StateCookie};

/// 单次 `Storage.setCookies` 最多携带的 cookie 条数。
pub const CDP_CHUNK_SIZE: usize = 500;

/// 单块注入等待 CDP 响应的超时（秒）。
pub const CDP_CHUNK_TIMEOUT_SECS: u64 = 15;

/// CDP `Network.CookieSameSite` 取值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CdpSameSite {
    /// `Strict`。
    Strict,
    /// `Lax`。
    Lax,
    /// `None`。
    None,
}

/// CDP `Storage.setCookies` 的单个 `CookieParam`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdpCookieParam {
    /// Cookie 名称。
    pub name: String,
    /// Cookie 值。
    pub value: String,
    /// Cookie 所属 URL（`{https|http}://{host}{path}`）。
    pub url: String,
    /// 仅域 cookie（`domain` 以 `.` 开头）才写 `domain`；host-only 不写。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// Cookie 路径。
    pub path: String,
    /// Unix 秒过期时间；session cookie 不写。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<i64>,
    /// 是否 Secure。
    pub secure: bool,
    /// 是否 `HttpOnly`。
    pub http_only: bool,
    /// `SameSite` 属性；未知不写。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_site: Option<CdpSameSite>,
}

/// 把一条 storageState cookie 映射为 CDP 参数。
///
/// 规则：
/// - 仅 `domain` 以 `.` 开头时写 `domain`（域 cookie），否则不写（host-only）；
/// - `__Host-` 前缀强制 `secure=true`、`path="/"`、不写 `domain`；
/// - `url` 为 `{https|http}://{host_without_leading_dot}{path}`（secure 用 https，否则 http）；
/// - `session=true` 或 `expires <= 0` 的 cookie 不写 `expires`；
/// - `SameSite=None` 且最终非 Secure 时降级为 `Lax`。
#[must_use]
pub fn state_cookie_to_cdp_param(cookie: &StateCookie) -> CdpCookieParam {
    let is_host_prefix = cookie.name.starts_with("__Host-");
    let secure = cookie.secure || is_host_prefix;
    let path = if is_host_prefix || cookie.path.is_empty() {
        "/".to_string()
    } else {
        cookie.path.clone()
    };
    let host = cookie.domain.trim_start_matches('.');
    let scheme = if secure { "https" } else { "http" };
    let url = format!("{scheme}://{host}{path}");
    let domain = if is_host_prefix || !cookie.domain.starts_with('.') {
        None
    } else {
        Some(cookie.domain.clone())
    };
    let expires = if cookie.session || cookie.expires <= 0 { None } else { Some(cookie.expires) };
    let same_site = cookie.same_site.map(|s| match s {
        SameSite::Strict => CdpSameSite::Strict,
        SameSite::Lax => CdpSameSite::Lax,
        SameSite::None => {
            if secure {
                CdpSameSite::None
            } else {
                CdpSameSite::Lax
            }
        }
    });
    CdpCookieParam {
        name: cookie.name.clone(),
        value: cookie.value.clone(),
        url,
        domain,
        path,
        expires,
        secure,
        http_only: cookie.http_only,
        same_site,
    }
}

/// 批量映射。
#[must_use]
pub fn state_cookies_to_cdp_params(cookies: &[StateCookie]) -> Vec<CdpCookieParam> {
    cookies.iter().map(state_cookie_to_cdp_param).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(name: &str, domain: &str, secure: bool) -> StateCookie {
        StateCookie {
            name: name.into(),
            value: "v".into(),
            domain: domain.into(),
            path: "/app".into(),
            expires: 2_000_000_000,
            size: 2,
            http_only: true,
            secure,
            session: false,
            same_site: Some(SameSite::Lax),
        }
    }

    #[test]
    fn domain_cookie_keeps_leading_dot_domain() {
        let param = state_cookie_to_cdp_param(&cookie("sid", ".example.com", true));
        assert_eq!(param.domain.as_deref(), Some(".example.com"));
        assert_eq!(param.url, "https://example.com/app");
        assert_eq!(param.path, "/app");
        assert_eq!(param.expires, Some(2_000_000_000));
        assert_eq!(param.same_site, Some(CdpSameSite::Lax));
        assert!(param.http_only);
    }

    #[test]
    fn host_only_cookie_omits_domain() {
        let param = state_cookie_to_cdp_param(&cookie("sid", "example.com", false));
        assert_eq!(param.domain, None);
        assert_eq!(param.url, "http://example.com/app");
        assert_eq!(param.same_site, Some(CdpSameSite::Lax));
    }

    #[test]
    fn host_prefix_forces_secure_root_path_and_no_domain() {
        let mut c = cookie("__Host-sid", ".example.com", false);
        c.path = "/ignored".into();
        let param = state_cookie_to_cdp_param(&c);
        assert!(param.secure);
        assert_eq!(param.path, "/");
        assert_eq!(param.domain, None);
        assert_eq!(param.url, "https://example.com/");
    }

    #[test]
    fn session_cookie_omits_expires() {
        let mut c = cookie("sid", "example.com", true);
        c.session = true;
        c.expires = -1;
        assert_eq!(state_cookie_to_cdp_param(&c).expires, None);
        c.session = false;
        c.expires = 0;
        assert_eq!(state_cookie_to_cdp_param(&c).expires, None);
    }

    #[test]
    fn same_site_none_downgrades_when_insecure() {
        let mut c = cookie("sid", "example.com", true);
        c.same_site = Some(SameSite::None);
        assert_eq!(state_cookie_to_cdp_param(&c).same_site, Some(CdpSameSite::None));
        c.secure = false;
        assert_eq!(state_cookie_to_cdp_param(&c).same_site, Some(CdpSameSite::Lax));

        c.same_site = Some(SameSite::Strict);
        assert_eq!(state_cookie_to_cdp_param(&c).same_site, Some(CdpSameSite::Strict));
        c.same_site = None;
        assert_eq!(state_cookie_to_cdp_param(&c).same_site, None);
    }

    #[test]
    fn serializes_camel_case_and_skips_absent_fields() {
        let mut c = cookie("__Host-sid", "example.com", false);
        c.session = true;
        c.expires = -1;
        c.same_site = None;
        let value = serde_json::to_value(state_cookie_to_cdp_param(&c)).unwrap();
        assert_eq!(value["httpOnly"], true);
        assert!(value.get("domain").is_none());
        assert!(value.get("expires").is_none());
        assert!(value.get("sameSite").is_none());
        assert_eq!(value["secure"], true);
        assert_eq!(value["url"], "https://example.com/");
    }
}
