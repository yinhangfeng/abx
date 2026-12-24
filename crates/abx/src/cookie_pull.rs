//! sink 侧 cookie 补拉：通过 hub 控制面请求 source 立即重推快照。
//!
//! 数据仍走现有 9998 push 通道；本模块只负责控制面请求、选择 hub 与更新
//! `meta.json` 的精确 `generatedAt`，不新增 source 端口。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};

use crate::config::LoadedConfig;
use crate::cookie_sync::{
    read_snapshot_meta, source_sidecar_path, update_snapshot_meta_generated_at,
};
use crate::node_client::ClientUplink;

/// `abw` 自动补拉的默认快照最大年龄（秒）。
pub const DEFAULT_MAX_AGE_SECS: i64 = 120;

/// 读取 `ABX_COOKIE_MAX_AGE_SECS`。非法、负数或溢出值回落到默认 120 秒；
/// `0` 是有效值，表示每次启动都补拉。
#[must_use]
pub fn max_age_secs_from_env() -> i64 {
    parse_max_age_secs(std::env::var("ABX_COOKIE_MAX_AGE_SECS").ok().as_deref())
}

fn parse_max_age_secs(raw: Option<&str>) -> i64 {
    raw.and_then(|value| value.trim().parse::<u64>().ok())
        .and_then(|value| i64::try_from(value).ok())
        .unwrap_or(DEFAULT_MAX_AGE_SECS)
}

/// 一次补拉的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshReport {
    /// source 稳定 uid。
    pub source_uid: String,
    /// 快照 cookie 条数。
    pub cookies: usize,
    /// 快照生成时间（Unix 秒）。
    pub generated_at: i64,
    /// 实际使用的 hub 显示名。
    pub hub: String,
}

/// 当前时间（Unix 秒）。
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
}

/// 返回本地快照年龄（秒）；没有 meta/sidecar 时返回 None。
#[must_use]
pub fn snapshot_age_secs(loaded: &LoadedConfig, source_uid: &str) -> Option<i64> {
    let meta = read_snapshot_meta(&loaded.paths.home, source_uid)?;
    Some(unix_now().saturating_sub(meta.received_at).max(0))
}

/// 快照是否超过 TTL；缺失视为过期。
#[must_use]
pub fn is_stale(loaded: &LoadedConfig, source_uid: &str, max_age_secs: i64) -> bool {
    let max_age_secs = if max_age_secs < 0 { DEFAULT_MAX_AGE_SECS } else { max_age_secs };
    snapshot_age_secs(loaded, source_uid).is_none_or(|age| age >= max_age_secs)
}

/// 通过 hub 请求 source 补推快照，并更新 sink 的 `meta.json`。
///
/// `hub_selector` 为 None 时依次尝试所有已配置 hub；只使用声明
/// `cookie_refresh_v1` 的 hub。`target` 可为 source 稳定 uid 或显示名。
///
/// # Errors
///
/// 所有 hub 都不可用、hub 版本过旧、source 离线/未授权或补推失败时返回错误。
#[expect(
    clippy::too_many_lines,
    reason = "补拉需要依次处理多 hub、能力探测、身份解析与错误聚合，拆开会丢失失败上下文"
)]
pub async fn refresh_source(
    loaded: &LoadedConfig,
    target: &str,
    hub_selector: Option<&str>,
) -> Result<RefreshReport> {
    let uplinks =
        crate::node_client::resolve_uplinks(&loaded.config.node).map_err(|err| anyhow!("{err}"))?;
    let selected: Vec<&ClientUplink> = match hub_selector.map(str::trim).filter(|s| !s.is_empty()) {
        Some(selector) => {
            let matches: Vec<_> = uplinks
                .iter()
                .filter(|uplink| {
                    uplink.uid == selector || uplink.name == selector || uplink.address == selector
                })
                .collect();
            if matches.is_empty() {
                return Err(anyhow!(
                    "未找到 hub `{selector}`（可用 `abx node hub list` 查看 uid/名称/地址）"
                ));
            }
            matches
        }
        None => uplinks.iter().collect(),
    };
    let mut errors = Vec::new();
    for uplink in selected {
        if uplink.token.trim().is_empty() || uplink.node_key.trim().is_empty() {
            errors.push(format!("hub `{}`: 尚未获取节点网络身份", uplink.name));
            continue;
        }
        let socket = match crate::tunnel::resolve_socket_addr(&uplink.address).await {
            Ok(socket) => socket,
            Err(err) => {
                errors.push(format!("hub `{}`: {err:#}", uplink.name));
                continue;
            }
        };
        let capabilities = match tokio::time::timeout(
            Duration::from_secs(5),
            crate::tunnel::hub_capabilities(socket),
        )
        .await
        {
            Ok(Ok(capabilities)) => capabilities,
            Ok(Err(err)) => {
                errors.push(format!("hub `{}`: {err:#}", uplink.name));
                continue;
            }
            Err(_) => {
                errors.push(format!("hub `{}`: 查询能力超时", uplink.name));
                continue;
            }
        };
        if !capabilities.iter().any(|cap| cap == abx_core::NODE_CAP_COOKIE_REFRESH) {
            errors.push(format!("hub `{}`: 版本过旧，不支持 cookie 补拉", uplink.name));
            continue;
        }
        let (source_uid, _source_id) = match tokio::time::timeout(
            Duration::from_secs(8),
            crate::tunnel::resolve_node_identity(socket, &uplink.token, target),
        )
        .await
        {
            Ok(Ok(identity)) => identity,
            Ok(Err(err)) => {
                errors.push(format!("hub `{}`: {err:#}", uplink.name));
                continue;
            }
            Err(_) => {
                errors.push(format!("hub `{}`: 解析 source 超时", uplink.name));
                continue;
            }
        };
        let result = tokio::time::timeout(
            Duration::from_secs(70),
            crate::tunnel::request_cookie_refresh(
                socket,
                &uplink.token,
                &uplink.source_node,
                &uplink.node_key,
                &source_uid,
            ),
        )
        .await;
        match result {
            Ok(Ok((cookies, generated_at))) => {
                let sidecar = source_sidecar_path(&loaded.paths.home, &source_uid);
                if !sidecar.exists() {
                    errors.push(format!(
                        "hub `{}`: source 返回成功但本地 sidecar 不存在: {}",
                        uplink.name,
                        sidecar.display()
                    ));
                    continue;
                }
                update_snapshot_meta_generated_at(
                    &loaded.paths.home,
                    &source_uid,
                    generated_at,
                    cookies,
                )
                .context("更新 cookie 快照 meta 失败")?;
                return Ok(RefreshReport {
                    source_uid,
                    cookies,
                    generated_at,
                    hub: uplink.name.clone(),
                });
            }
            Ok(Err(err)) => errors.push(format!("hub `{}`: {err:#}", uplink.name)),
            Err(_) => errors.push(format!("hub `{}`: 补拉超时", uplink.name)),
        }
    }
    Err(anyhow!("补拉 cookie 快照失败：{}", errors.join("；")))
}

/// 仅当本地快照缺失或超过 TTL 时补拉；未过期返回 None。
///
/// # Errors
///
/// 需要补拉但补拉失败时返回错误。
pub async fn refresh_if_stale(
    loaded: &LoadedConfig,
    source_uid: &str,
    max_age_secs: i64,
) -> Result<Option<RefreshReport>> {
    if !is_stale(loaded, source_uid, max_age_secs) {
        return Ok(None);
    }
    refresh_source(loaded, source_uid, None).await.map(Some)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::cookie_sync::write_snapshot_meta;
    use abx_core::config::{Config, DomainRules};
    use abx_core::paths::Paths;

    fn loaded(home: &std::path::Path) -> LoadedConfig {
        LoadedConfig {
            config: Config::default(),
            paths: Paths::resolve(home, |_| None),
            rules: DomainRules::default(),
            max_cookies: 3000,
        }
    }

    #[test]
    fn snapshot_age_and_ttl_follow_meta_received_at() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded(home.path());
        assert!(snapshot_age_secs(&loaded, "u-source").is_none());
        assert!(is_stale(&loaded, "u-source", 120));

        let now = unix_now();
        write_snapshot_meta(
            home.path(),
            "u-source",
            &crate::cookie_sync::CookieSnapshotMeta {
                source_uid: "u-source".to_string(),
                generated_at: Some(now - 500),
                received_at: now - 10,
                cookies: 3,
                snapshot_hash: String::new(),
            },
        )
        .unwrap();
        let age = snapshot_age_secs(&loaded, "u-source").unwrap();
        assert!((8..=12).contains(&age), "{age}");
        assert!(!is_stale(&loaded, "u-source", 120));
        assert!(!is_stale(&loaded, "u-source", -1));
        assert!(is_stale(&loaded, "u-source", 5));
        // TTL=0 时即使刚收到也视为过期，供每次启动都补拉。
        assert!(is_stale(&loaded, "u-source", 0));
    }

    #[test]
    fn max_age_env_parsing_rejects_negative_and_invalid_values() {
        assert_eq!(parse_max_age_secs(Some("0")), 0);
        assert_eq!(parse_max_age_secs(Some("120")), 120);
        assert_eq!(parse_max_age_secs(Some(" 3600 ")), 3600);
        assert_eq!(parse_max_age_secs(Some("-1")), DEFAULT_MAX_AGE_SECS);
        assert_eq!(parse_max_age_secs(Some("abc")), DEFAULT_MAX_AGE_SECS);
        assert_eq!(parse_max_age_secs(Some("")), DEFAULT_MAX_AGE_SECS);
        assert_eq!(parse_max_age_secs(None), DEFAULT_MAX_AGE_SECS);
        // 超过 i64 的极大值同样回落默认，避免溢出后变成负数。
        assert_eq!(parse_max_age_secs(Some("18446744073709551615")), DEFAULT_MAX_AGE_SECS);
    }

    #[test]
    fn pull_result_updates_generated_at_and_cookie_count() {
        let home = tempfile::tempdir().unwrap();
        let now = unix_now();
        update_snapshot_meta_generated_at(home.path(), "u-source", now - 1, 9).unwrap();
        let meta = read_snapshot_meta(home.path(), "u-source").unwrap();
        assert_eq!(meta.generated_at, Some(now - 1));
        assert_eq!(meta.cookies, 9);
        assert!(meta.received_at >= now - 1);
    }
}
