//! agent-browser / Playwright storageState 兼容的 cookie 模型。

use serde::{Deserialize, Serialize};
use thiserror::Error;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_cookie_fields_as_camel_case() {
        let state = BrowserState {
            cookies: vec![StateCookie {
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
            }],
            origins: Vec::new(),
        };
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
}
