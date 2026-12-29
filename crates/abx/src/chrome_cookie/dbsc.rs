//! 过滤不应从源 Mac 复制到 sink 的 Google 账号 session Cookie（DBSC 规则）。
//!
//! agentcookie 默认导出唯一实际会丢弃的类别是 Google/YouTube 账号 session cookie；
//! 这类 cookie 被复制到另一台机器可能触发 Google 吊销会话并登出源 Mac。

const GOOGLE_SESSION_COOKIE_NAMES: &[&str] = &[
    "SID",
    "HSID",
    "SSID",
    "APISID",
    "SAPISID",
    "SIDCC",
    "LSID",
    "OSID",
    "LOGIN_INFO",
    "__Secure-1PAPISID",
    "__Secure-3PAPISID",
    "__Secure-OSID",
    "__Host-1PLSID",
    "__Host-3PLSID",
    "__Host-GAPS",
];

const GOOGLE_SESSION_COOKIE_PREFIXES: &[&str] = &["__Secure-1PSID", "__Secure-3PSID"];

/// 判断一条 Cookie 是否必须跳过（不随快照推送）。
#[must_use]
pub fn should_skip(host_key: &str, name: &str) -> bool {
    if !is_google_or_youtube_host(host_key) {
        return false;
    }
    GOOGLE_SESSION_COOKIE_NAMES.contains(&name)
        || GOOGLE_SESSION_COOKIE_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

fn is_google_or_youtube_host(host_key: &str) -> bool {
    let host = host_key.trim_matches('.').to_ascii_lowercase();
    if host == "youtube.com" || host.ends_with(".youtube.com") {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let Some(pos) = labels.iter().position(|label| *label == "google") else {
        return false;
    };
    match &labels[pos + 1..] {
        [tld] => !tld.is_empty(),
        [second, tld] => {
            matches!(*second, "co" | "com")
                && tld.len() == 2
                && tld.chars().all(|ch| ch.is_ascii_alphabetic())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_google_account_session_cookies() {
        for (host, name) in [
            ("google.com", "SID"),
            (".google.com", "__Secure-1PSID"),
            ("accounts.google.com", "HSID"),
            ("www.google.co.uk", "__Secure-3PSIDTS"),
            ("mail.google.com.au", "__Secure-OSID"),
            (".google.de.", "SID"),
            ("google.dev", "SID"),
            ("youtube.com", "LOGIN_INFO"),
            (".m.youtube.com", "__Host-GAPS"),
        ] {
            assert!(should_skip(host, name), "{host} {name}");
        }
    }

    #[test]
    fn keeps_non_google_hosts_and_regular_cookies() {
        for (host, name) in [
            ("google.com", "NID"),
            ("accounts.google.com", "AEC"),
            ("evilgoogle.com", "SID"),
            ("google.evil.com", "SID"),
            ("notyoutube.com", "SID"),
            ("example.com", "SID"),
            ("youtube.com", "PREF"),
        ] {
            assert!(!should_skip(host, name), "{host} {name}");
        }
    }
}
