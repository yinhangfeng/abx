//! `abx status`：汇总 state / sidecar / 注册表 / 最近一次 watch 注入 / skill / 节点网络状态。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::LoadedConfig;
use crate::cookie_sync::{
    CookieSourceState, CookieSourceStatus, collect_source_statuses, default_source,
    read_cookie_source_state, resolve_sidecar_path,
};
use crate::inject::read_state_cookies;
use crate::registry::RegistryStore;
use crate::skill::{DEFAULT_SKILL_NAME, SKILL_MARKER, skill_file_path};
use crate::sync::{read_sidecar, unix_now, write_atomic};
use crate::system::System;

/// watcher 最近一次注入记录文件名（位于 `<cache_dir>`）。
pub const WATCH_STATE_FILE: &str = "watch-state.json";

/// watcher 最近一次成功注入的摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchState {
    /// 最近一次注入时间（Unix 秒）。
    pub last_inject_at: i64,
    /// 注入的 session 数。
    pub sessions: usize,
    /// 注入的 cookie 总数。
    pub cookies: usize,
}

/// watch 状态文件路径。
#[must_use]
pub fn watch_state_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join(WATCH_STATE_FILE)
}

/// 记录最近一次注入（供 `abx status` / `abx doctor` 展示）。
///
/// # Errors
///
/// 序列化或写文件失败时返回错误。
pub fn write_watch_state(cache_dir: &Path, sessions: usize, cookies: usize) -> Result<()> {
    let state = WatchState { last_inject_at: unix_now(), sessions, cookies };
    let json = serde_json::to_string(&state).context("序列化 watch 状态失败")?;
    write_atomic(&watch_state_path(cache_dir), &format!("{json}\n"))
}

/// 读取最近一次注入摘要；不存在或解析失败返回 `None`。
#[must_use]
pub fn read_watch_state(cache_dir: &Path) -> Option<WatchState> {
    let text = std::fs::read_to_string(watch_state_path(cache_dir)).ok()?;
    serde_json::from_str::<WatchState>(text.trim()).ok()
}

/// state / sidecar 文件摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStatus {
    /// 文件路径。
    pub path: PathBuf,
    /// 是否存在。
    pub exists: bool,
    /// 修改时间（Unix 秒）。
    pub modified_at: Option<i64>,
    /// 条目数（state 为 cookie 数，sidecar 为行数）。
    pub count: Option<usize>,
}

/// 注册表摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryStatus {
    /// 注册表路径。
    pub path: PathBuf,
    /// 条目总数。
    pub entries: usize,
    /// 其中可注入的活跃 managed session 数。
    pub active_managed: usize,
}

/// skill 状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillStatus {
    /// skill 名。
    pub name: String,
    /// `SKILL.md` 路径。
    pub path: PathBuf,
    /// 是否已安装 abw 改版 skill。
    pub installed: bool,
    /// 读取 `SKILL.md` 失败时的错误信息（区分“未安装”与“无法读取”）。
    pub read_error: Option<String>,
}

/// 单个上游 hub 的配置摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeHubStatus {
    /// hub 名称。
    pub name: String,
    /// hub 地址。
    pub address: String,
    /// 是否已获取该 hub 的 token（只报告布尔值）。
    pub has_network_token: bool,
}

/// 单个对端（`[[node.peers]]`）的配置摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodePeerStatus {
    /// 本机内唯一对端名称。
    pub name: String,
    /// 经哪个 hub 路由。
    pub hub: String,
    /// 对端节点 id（`hub` 表示 hub 自身）。
    pub node_id: String,
    /// 是否启用该对端条目。
    pub enabled: bool,
    /// 是否允许向该对端推送 cookie（出站）。
    pub send_cookie: bool,
    /// 是否允许该对端访问本机 Chrome（入站，需 allowlist）。
    pub allow_chrome: bool,
}

/// 节点网络配置摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeStatus {
    /// 本机节点角色（hub / node；旧配置可能缺省）。
    pub role: Option<abx_core::config::NodeRole>,
    /// 本节点 id。
    pub id: Option<String>,
    /// 本节点说明。
    pub description: String,
    /// 监听地址。
    pub listen: String,
    /// hub 角色自身的共享 token 是否已配置（普通 node 通常为空）。
    pub has_network_token: bool,
    /// 是否已生成 `node_key`（等待审批/自动申请加入的节点身份）。
    pub has_node_key: bool,
    /// cookie 同步角色。
    pub cookie_sync: abx_core::config::CookieSyncMode,
    /// 本机 Chrome 入站访问策略。
    pub chrome_access: abx_core::config::ChromeAccessMode,
    /// 已配置的上游 hub 列表。
    pub hubs: Vec<NodeHubStatus>,
    /// 统一的对端配置列表。
    pub peers: Vec<NodePeerStatus>,
}

/// `abx status` 汇总结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReport {
    /// storageState 文件。
    pub state: FileStatus,
    /// sidecar SQLite 文件。
    pub sidecar: FileStatus,
    /// session 注册表。
    pub registry: RegistryStatus,
    /// 最近一次 watch 注入。
    pub last_inject: Option<WatchState>,
    /// skill 状态。
    pub skill: SkillStatus,
    /// 当前默认 cookie source（`None` 表示尚无默认 source 或使用旧 sidecar）。
    pub default_cookie_source: Option<String>,
    /// sink 上已收到的所有 cookie source。
    pub cookie_sources: Vec<CookieSourceStatus>,
    /// source 本机最近一次 Chrome Cookie 导出状态（存在状态文件时返回）。
    pub cookie_source_state: Option<CookieSourceState>,
    /// 节点网络配置。
    pub node: NodeStatus,
}

/// 收集状态摘要（不因单项读取失败而失败）。
#[must_use]
pub fn collect(loaded: &LoadedConfig, sys: &dyn System) -> StatusReport {
    let state_path = loaded.state_path().to_path_buf();
    let state_exists = sys.exists(&state_path);
    let state_count =
        if state_exists { read_state_cookies(&state_path).ok().map(|c| c.len()) } else { None };
    let state = FileStatus {
        modified_at: sys.modified(&state_path),
        exists: state_exists,
        count: state_count,
        path: state_path,
    };

    let sidecar_path =
        resolve_sidecar_path(loaded, None).unwrap_or_else(|_| loaded.sidecar_db().to_path_buf());
    let sidecar_exists = sys.exists(&sidecar_path);
    let sidecar_count =
        if sidecar_exists { read_sidecar(&sidecar_path).ok().map(|rows| rows.len()) } else { None };
    let sidecar = FileStatus {
        modified_at: sys.modified(&sidecar_path),
        exists: sidecar_exists,
        count: sidecar_count,
        path: sidecar_path,
    };

    let registry_path = loaded.paths.registry_path();
    let registry = RegistryStore::new(registry_path.clone()).load().map_or_else(
        |_| RegistryStatus { path: registry_path.clone(), entries: 0, active_managed: 0 },
        |reg| RegistryStatus {
            path: registry_path.clone(),
            entries: reg.len(),
            active_managed: reg.entries().filter(|(_, e)| e.injectable()).count(),
        },
    );

    let skill_path = skill_file_path(loaded, DEFAULT_SKILL_NAME);
    let (skill_installed, skill_read_error) = match sys.read_to_string(&skill_path) {
        Ok(Some(text)) => (text.contains(SKILL_MARKER), None),
        Ok(None) => (false, None),
        Err(err) => (false, Some(format!("{err:#}"))),
    };

    StatusReport {
        state,
        sidecar,
        registry,
        last_inject: read_watch_state(&loaded.paths.cache_dir),
        skill: SkillStatus {
            name: DEFAULT_SKILL_NAME.to_string(),
            path: skill_path,
            installed: skill_installed,
            read_error: skill_read_error,
        },
        default_cookie_source: default_source(loaded),
        cookie_sources: collect_source_statuses(loaded, sys),
        cookie_source_state: read_cookie_source_state(&loaded.paths.cache_dir),
        node: NodeStatus {
            role: loaded.config.node.role,
            id: loaded.config.node.id.clone(),
            description: loaded.config.node.description.clone(),
            listen: loaded.config.node.listen.clone(),
            has_network_token: !loaded.config.node.network_token.trim().is_empty(),
            has_node_key: loaded
                .config
                .node
                .node_key
                .as_deref()
                .is_some_and(|v| !v.trim().is_empty()),
            cookie_sync: loaded.config.node.cookie_sync,
            chrome_access: loaded.config.node.chrome_access,
            hubs: loaded
                .config
                .node
                .hubs
                .iter()
                .map(|hub| NodeHubStatus {
                    name: hub.name.clone(),
                    address: hub.address.clone(),
                    has_network_token: !hub.network_token.trim().is_empty(),
                })
                .collect(),
            peers: loaded
                .config
                .node
                .peers
                .iter()
                .map(|peer| NodePeerStatus {
                    name: peer.name.clone(),
                    hub: peer.hub.clone(),
                    node_id: peer.node_id.clone(),
                    enabled: peer.enabled,
                    send_cookie: peer.send_cookie,
                    allow_chrome: peer.allow_chrome,
                })
                .collect(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use abx_core::config::{Config, DomainRules};
    use abx_core::paths::Paths;

    #[test]
    fn collect_on_empty_home_reports_absent_files() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(home.path(), |_| None);
        let loaded = LoadedConfig {
            config: Config::default(),
            paths,
            rules: DomainRules::default(),
            max_cookies: 3000,
        };
        let report = collect(&loaded, &crate::system::RealSystem);
        assert!(!report.state.exists);
        assert!(!report.sidecar.exists);
        assert_eq!(report.registry.entries, 0);
        assert_eq!(report.registry.active_managed, 0);
        assert!(report.last_inject.is_none());
        assert!(!report.skill.installed);
        let json = serde_json::to_value(&report).unwrap();
        assert!(json["state"]["exists"].is_boolean());
        assert!(json["skill"]["installed"].is_boolean());
    }

    #[test]
    fn watch_state_roundtrip() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join(".cache/abx");
        assert!(read_watch_state(&cache).is_none());
        write_watch_state(&cache, 2, 42).unwrap();
        let state = read_watch_state(&cache).unwrap();
        assert_eq!(state.sessions, 2);
        assert_eq!(state.cookies, 42);
        assert!(state.last_inject_at > 0);
    }

    #[test]
    fn collect_reports_cookie_source_state() {
        use crate::cookie_sync::{
            CookieSourceState, CookieSourceStateKind, write_cookie_source_state,
        };

        let home = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(home.path(), |_| None);
        let loaded = LoadedConfig {
            config: Config::default(),
            paths,
            rules: DomainRules::default(),
            max_cookies: 3000,
        };
        let before = collect(&loaded, &crate::system::RealSystem);
        assert!(before.cookie_source_state.is_none());

        write_cookie_source_state(
            &loaded.paths.cache_dir,
            &CookieSourceState {
                status: CookieSourceStateKind::NeedsAuthorization,
                updated_at: 100,
                last_success_at: None,
                last_error: Some("keychain timed out".into()),
                hint: Some("abx cookie setup-keychain".into()),
            },
        )
        .unwrap();
        let report = collect(&loaded, &crate::system::RealSystem);
        let state = report.cookie_source_state.as_ref().expect("应读取 source 状态文件");
        assert_eq!(state.status, CookieSourceStateKind::NeedsAuthorization);
        assert!(state.hint.as_deref().unwrap_or_default().contains("abx cookie setup-keychain"));
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["cookieSourceState"]["status"], "needs_authorization");
    }
}
