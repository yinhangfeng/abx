//! session 注册表（`~/.cache/abx/sessions.json`）的数据模型与纯逻辑。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 当前注册表文件格式版本。
pub const REGISTRY_VERSION: u32 = 1;

/// session 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    /// 通过 `abw` 启动的 session（可按 `cookie_sync` 决定是否注入）。
    Managed,
    /// 连接外部浏览器的 session（`--cdp` / `--auto-connect` / `--remote`），永不注入。
    External,
}

/// 注册表中的单条 session 记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEntry {
    /// 是否允许 watcher / inject 注入 cookie（`--no-cookie-sync` 启动的为 `false`）。
    pub cookie_sync: bool,
    /// session 类型。
    pub kind: SessionKind,
    /// 最近一次更新时间（Unix 秒）。
    pub updated_at: u64,
    /// 使用的显式 cookie source uid；`None` 表示未指定 / 旧默认 source。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookie_source: Option<String>,
    /// 托管节点 profile 归属（`node:<source-uid>`）；仅 `--profile node:<uid>` 启动时记录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// 是否因 `--session-scope` 推导失败而回退到未隔离的默认 session。
    #[serde(default, skip_serializing_if = "is_false")]
    pub session_scope_fallback: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "serde skip_serializing_if 要求传入 &bool")]
const fn is_false(value: &bool) -> bool {
    !*value
}

impl SessionEntry {
    /// 是否允许注入：必须是 managed 且未关闭 cookie 同步。
    #[must_use]
    pub fn injectable(&self) -> bool {
        self.kind == SessionKind::Managed && self.cookie_sync
    }

    /// 不允许注入时返回跳过原因（`"external"` / `"disabled"`）。
    #[must_use]
    pub fn skip_reason(&self) -> Option<&'static str> {
        if self.kind == SessionKind::External {
            Some("external")
        } else if !self.cookie_sync {
            Some("disabled")
        } else {
            None
        }
    }
}

/// 最近一次 `--session-scope` 推导失败并回退默认 session 的记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeFallback {
    /// 触发回退的 scope 名（`worktree` / `cwd` / `git-root`）。
    pub scope: String,
    /// 发生时间（Unix 秒）。
    pub updated_at: u64,
}

/// 注册表文件内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Registry {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    sessions: BTreeMap<String, SessionEntry>,
    /// 最近一次 scope 推导失败回退默认 session 的标记（顶层，避免影响 watcher 的 session 集合）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_scope_fallback: Option<ScopeFallback>,
}

fn default_version() -> u32 {
    REGISTRY_VERSION
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

/// 注册表解析 / 序列化错误。
#[derive(Debug, Error)]
pub enum RegistryError {
    /// JSON 解析或序列化失败。
    #[error("注册表 JSON 处理失败: {0}")]
    Json(#[from] serde_json::Error),
}

impl Registry {
    /// 创建空注册表。
    #[must_use]
    pub fn new() -> Self {
        Self { version: REGISTRY_VERSION, sessions: BTreeMap::new(), session_scope_fallback: None }
    }

    /// 解析注册表 JSON。
    ///
    /// # Errors
    ///
    /// JSON 结构不符合预期时返回 [`RegistryError::Json`]。
    pub fn parse(json: &str) -> Result<Self, RegistryError> {
        let mut registry: Self = serde_json::from_str(json)?;
        if registry.version == 0 {
            registry.version = REGISTRY_VERSION;
        }
        Ok(registry)
    }

    /// 序列化为格式化 JSON。
    ///
    /// # Errors
    ///
    /// 序列化失败时返回 [`RegistryError::Json`]。
    pub fn to_json(&self) -> Result<String, RegistryError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// 写入（或覆盖）一条 session 记录（默认 source）。同名 session 后写覆盖前写。
    pub fn set(&mut self, name: &str, kind: SessionKind, cookie_sync: bool, now: u64) {
        self.set_with_source(name, kind, cookie_sync, None, now);
    }

    /// 写入（或覆盖）一条 session 记录并记录其使用的非默认 cookie source。
    pub fn set_with_source(
        &mut self,
        name: &str,
        kind: SessionKind,
        cookie_sync: bool,
        cookie_source: Option<&str>,
        now: u64,
    ) {
        self.set_with_source_meta(name, kind, cookie_sync, cookie_source, false, now);
    }

    /// 与 [`Self::set_with_source`] 相同，并记录是否因 session-scope 推导失败回退到默认 session。
    pub fn set_with_source_meta(
        &mut self,
        name: &str,
        kind: SessionKind,
        cookie_sync: bool,
        cookie_source: Option<&str>,
        session_scope_fallback: bool,
        now: u64,
    ) {
        self.set_with_source_profile_meta(
            name,
            kind,
            cookie_sync,
            cookie_source,
            None,
            session_scope_fallback,
            now,
        );
    }

    /// 写入一条完整 session 记录，包含托管 profile 归属。
    #[allow(
        clippy::too_many_arguments,
        reason = "注册表写入参数较多，集中一次构造以避免调用点遗漏字段"
    )]
    pub fn set_with_source_profile_meta(
        &mut self,
        name: &str,
        kind: SessionKind,
        cookie_sync: bool,
        cookie_source: Option<&str>,
        profile: Option<&str>,
        session_scope_fallback: bool,
        now: u64,
    ) {
        self.sessions.insert(
            name.to_string(),
            SessionEntry {
                cookie_sync,
                kind,
                updated_at: now,
                cookie_source: cookie_source.map(str::to_string),
                profile: profile.map(str::to_string),
                session_scope_fallback,
            },
        );
    }

    /// 记录最近一次 scope 推导失败回退（顶层标记）。
    pub fn mark_scope_fallback(&mut self, scope: &str, now: u64) {
        self.session_scope_fallback =
            Some(ScopeFallback { scope: scope.to_string(), updated_at: now });
    }

    /// 清除顶层 scope 回退标记（下一次成功推导后调用）。
    pub fn clear_scope_fallback(&mut self) {
        self.session_scope_fallback = None;
    }

    /// 读取顶层 scope 回退标记。
    #[must_use]
    pub fn scope_fallback(&self) -> Option<&ScopeFallback> {
        self.session_scope_fallback.as_ref()
    }

    /// 删除一条 session 记录。
    pub fn remove(&mut self, name: &str) -> Option<SessionEntry> {
        self.sessions.remove(name)
    }

    /// 读取一条 session 记录。
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SessionEntry> {
        self.sessions.get(name)
    }

    /// 遍历所有记录（按 session 名字典序）。
    pub fn entries(&self) -> impl Iterator<Item = (&String, &SessionEntry)> {
        self.sessions.iter()
    }

    /// 记录条数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// 清理不在 `active` 中的注册项，返回被清理的 session 名（按字典序）。
    pub fn prune_inactive(&mut self, active: &[String]) -> Vec<String> {
        let active_set: BTreeSet<&str> = active.iter().map(String::as_str).collect();
        let stale: Vec<String> = self
            .sessions
            .keys()
            .filter(|name| !active_set.contains(name.as_str()))
            .cloned()
            .collect();
        for name in &stale {
            self.sessions.remove(name);
        }
        stale
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_registry_serializes_expected_shape() {
        let mut registry = Registry::new();
        registry.set("worktree-1", SessionKind::Managed, true, 1_766_000_000);
        let json: serde_json::Value = serde_json::from_str(&registry.to_json().unwrap()).unwrap();
        assert_eq!(json["version"], 1);
        assert_eq!(json["sessions"]["worktree-1"]["cookieSync"], true);
        assert_eq!(json["sessions"]["worktree-1"]["kind"], "managed");
        assert_eq!(json["sessions"]["worktree-1"]["updatedAt"], 1_766_000_000_u64);
        assert!(json["sessions"]["worktree-1"].get("cookieSource").is_none());
        registry.set_with_source("worktree-2", SessionKind::Managed, true, Some("mac-2"), 1);
        let json: serde_json::Value = serde_json::from_str(&registry.to_json().unwrap()).unwrap();
        assert_eq!(json["sessions"]["worktree-2"]["cookieSource"], "mac-2");
        registry.set_with_source_profile_meta(
            "worktree-3",
            SessionKind::Managed,
            true,
            Some("mac-2"),
            Some("node:mac-2"),
            false,
            1,
        );
        let json: serde_json::Value = serde_json::from_str(&registry.to_json().unwrap()).unwrap();
        assert_eq!(json["sessions"]["worktree-3"]["profile"], "node:mac-2");
        let parsed = Registry::parse(&registry.to_json().unwrap()).unwrap();
        assert_eq!(parsed.get("worktree-3").unwrap().profile.as_deref(), Some("node:mac-2"));
        assert!(parsed.get("worktree-2").unwrap().profile.is_none());
    }

    #[test]
    fn later_write_overrides_earlier_for_same_session() {
        let mut registry = Registry::new();
        registry.set("dev", SessionKind::Managed, true, 10);
        registry.set("dev", SessionKind::Managed, false, 20);
        let entry = registry.get("dev").unwrap();
        assert!(!entry.cookie_sync);
        assert_eq!(entry.kind, SessionKind::Managed);
        assert_eq!(entry.updated_at, 20);
        assert!(!entry.injectable());
        assert_eq!(entry.skip_reason(), Some("disabled"));

        registry.set("dev", SessionKind::External, true, 30);
        let entry = registry.get("dev").unwrap();
        assert_eq!(entry.kind, SessionKind::External);
        assert_eq!(entry.skip_reason(), Some("external"));
        assert!(!entry.injectable());
    }

    #[test]
    fn parse_roundtrip_and_missing_fields_defaulted() {
        let registry = Registry::parse(r#"{"sessions":{}}"#).unwrap();
        assert_eq!(registry.len(), 0);
        let parsed = Registry::parse(
            r#"{"version":1,"sessions":{"a":{"cookieSync":true,"kind":"managed","updatedAt":5}}}"#,
        )
        .unwrap();
        assert_eq!(parsed.get("a").unwrap().kind, SessionKind::Managed);
        assert!(parsed.get("a").unwrap().injectable());
        assert!(Registry::parse("not json").is_err());
    }

    #[test]
    fn prune_inactive_removes_only_missing_entries() {
        let mut registry = Registry::new();
        registry.set("active-1", SessionKind::Managed, true, 1);
        registry.set("active-2", SessionKind::Managed, false, 1);
        registry.set("gone", SessionKind::Managed, true, 1);
        let pruned = registry.prune_inactive(&["active-1".to_string(), "active-2".to_string()]);
        assert_eq!(pruned, vec!["gone".to_string()]);
        assert_eq!(registry.len(), 2);
        assert!(registry.get("gone").is_none());
    }

    #[test]
    fn remove_returns_removed_entry() {
        let mut registry = Registry::new();
        registry.set("x", SessionKind::Managed, true, 1);
        assert!(registry.remove("x").is_some());
        assert!(registry.remove("x").is_none());
        assert!(registry.is_empty());
    }
}
