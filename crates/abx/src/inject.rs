//! 手动注入（`abx inject`）与批量注入共用的逻辑。

use std::path::Path;

use abx_core::registry::Registry;
use abx_core::state::{BrowserState, StateCookie};
use anyhow::{Context, Result, anyhow};
use serde::Serialize;

use crate::agent_browser::SessionQuerier;
use crate::cdp::CookieInjector;
use crate::config::LoadedConfig;
use crate::registry::RegistryStore;
use crate::sync::sync;

/// 成功注入的一条目标记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InjectedEntry {
    /// 注入目标（CDP WebSocket URL 或用户提供的端点）。
    pub target: String,
    /// 对应 session 名（`--cdp` 手动端点时为 `null`）。
    pub session: Option<String>,
    /// 提交的 cookie 条数。
    pub cookies: usize,
    /// 完成的块数。
    pub chunks: usize,
}

/// 被跳过的一条注册项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedEntry {
    /// session 名。
    pub session: String,
    /// 跳过原因：`unregistered`（活跃但未登记）、`disabled`、`external`、
    /// `source-unavailable`（已知 source 本次加载失败）、`other-source`（不属于本次 source）。
    pub reason: String,
}

/// 一条失败或 CDP 返回的错误。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorEntry {
    /// 目标标识（如 `session:foo`、`state`、`agent-browser`）。
    pub target: String,
    /// 错误信息。
    pub error: String,
}

/// 注入报告（`--json` 的 `data`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InjectReport {
    /// 成功注入的目标。
    pub injected: Vec<InjectedEntry>,
    /// 跳过的注册项。
    pub skipped: Vec<SkippedEntry>,
    /// 错误列表。
    pub errors: Vec<ErrorEntry>,
    /// dry-run 时将被注入的 session 名。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub would_inject: Vec<String>,
}

impl InjectReport {
    /// 是否没有任何注入且存在错误（CLI 用于决定退出码）。
    #[must_use]
    pub fn failed(&self) -> bool {
        !self.errors.is_empty() && self.injected.is_empty()
    }
}

/// 读取默认 source 当前 state 里的 cookie；`no_sync=false` 时先按 mtime 刷新 state。
///
/// # Errors
///
/// 同步失败、state 不存在或 JSON 无法解析时返回错误。
pub fn load_state_cookies(loaded: &LoadedConfig, no_sync: bool) -> Result<Vec<StateCookie>> {
    load_state_cookies_for_source(loaded, no_sync, None)
}

/// 读取指定 source（`None` 为默认 source）的 state cookie；`no_sync=false` 时先刷新 state。
///
/// # Errors
///
/// source 非法、同步失败、state 不存在或 JSON 无法解析时返回错误。
pub fn load_state_cookies_for_source(
    loaded: &LoadedConfig,
    no_sync: bool,
    source: Option<&str>,
) -> Result<Vec<StateCookie>> {
    let options = crate::cookie_sync::sync_options_for_source(loaded, source, false)?;
    if !no_sync {
        sync(&options)?;
    }
    read_state_cookies(&options.state_path)
}

/// 直接从 state 文件读取 cookie。
///
/// # Errors
///
/// state 文件不存在或 JSON 无法解析时返回错误。
pub fn read_state_cookies(state_path: &Path) -> Result<Vec<StateCookie>> {
    if !state_path.exists() {
        return Err(anyhow!("state 不存在：{}（请先运行 abx sync）", state_path.display()));
    }
    let text = std::fs::read_to_string(state_path)
        .with_context(|| format!("读取 state 失败: {}", state_path.display()))?;
    let state: BrowserState = serde_json::from_str(&text)
        .with_context(|| format!("解析 state JSON 失败: {}", state_path.display()))?;
    Ok(state.cookies)
}

/// 向一个 session 注入：先取 `cdp-url`，再发 cookie；失败记入 `report.errors`，不抛错。
pub async fn inject_session(
    querier: &dyn SessionQuerier,
    session: &str,
    cookies: &[StateCookie],
    injector: &dyn CookieInjector,
    report: &mut InjectReport,
) {
    let target_label = format!("session:{session}");
    let ws_url = match querier.cdp_url(session) {
        Ok(url) => url,
        Err(err) => {
            report.errors.push(ErrorEntry { target: target_label, error: format!("{err:#}") });
            return;
        }
    };
    match injector.inject(&ws_url, cookies).await {
        Ok(injection) => {
            report.injected.push(InjectedEntry {
                target: ws_url,
                session: Some(session.to_string()),
                cookies: injection.total,
                chunks: injection.chunks,
            });
            for message in injection.errors {
                report.errors.push(ErrorEntry { target: target_label.clone(), error: message });
            }
        }
        Err(err) => {
            report.errors.push(ErrorEntry { target: target_label, error: format!("{err:#}") });
        }
    }
}

/// 向任意 CDP 端点注入（`--cdp`）。
pub async fn inject_cdp_endpoint(
    cdp: &str,
    cookies: &[StateCookie],
    injector: &dyn CookieInjector,
    report: &mut InjectReport,
) {
    match injector.inject(cdp, cookies).await {
        Ok(injection) => {
            report.injected.push(InjectedEntry {
                target: cdp.to_string(),
                session: None,
                cookies: injection.total,
                chunks: injection.chunks,
            });
            for message in injection.errors {
                report.errors.push(ErrorEntry { target: cdp.to_string(), error: message });
            }
        }
        Err(err) => {
            report.errors.push(ErrorEntry { target: cdp.to_string(), error: format!("{err:#}") });
        }
    }
}

/// `inject_managed_sessions` 的输入参数。
pub struct ManagedInjectOpts<'a> {
    /// 当前活跃 session 列表（来自 `agent-browser session list`）。
    pub active_sessions: &'a [String],
    /// 待注入的 cookie。
    pub cookies: &'a [StateCookie],
    /// 当前 watcher/inject 对应的规范化 source key（None 为默认 source）。
    pub cookie_source: Option<&'a str>,
    /// 该 source 是否就是当前默认 source：为 `true` 时，注册表里未记录 `cookieSource`
    /// 的旧 session（升级前按默认 source 启动）也应被视为归属本 source。
    pub legacy_matches_source: bool,
    /// 查询 session 的 cdp-url。
    pub querier: &'a dyn SessionQuerier,
    /// 实际执行注入的注入器。
    pub injector: &'a dyn CookieInjector,
    /// 为 `true` 时只列出将注入的 session，不发 CDP。
    pub dry_run: bool,
}

/// `inject_managed_sessions` 的输出。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagedInjectResult {
    /// 被清理的不活跃注册项。
    pub pruned: Vec<String>,
    /// `dry_run` 时将被注入的 session 名。
    pub would_inject: Vec<String>,
}

/// 某个 source key 对应的 Cookie 快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCookieGroup {
    /// 注册表中的 source key；`None` 仅表示未指定 source 的默认/旧 session。
    pub cookie_source: Option<String>,
    /// 该 source 的 state cookie。
    pub cookies: Vec<StateCookie>,
}

/// 一次加载全部 source 的结果。
#[derive(Debug, Clone, Default)]
pub struct AllSourceCookies {
    /// 成功读取的 source 分组。
    pub groups: Vec<SourceCookieGroup>,
    /// 是否有任一 group 重建了 state。
    pub rebuilt: bool,
    /// 单个 source 加载失败的错误（不阻断其他 source）。
    pub errors: Vec<ErrorEntry>,
    /// 所有已知 source key（包括加载失败的），用于区分 `source-unavailable` 与 `other-source`。
    pub known_sources: Vec<Option<String>>,
}

/// 单个 source 的加载结果：部分失败不阻断其他 source。
struct GroupLoad {
    /// 成功读取到的分组；失败时为 `None`。
    group: Option<SourceCookieGroup>,
    /// 是否重建了该 source 的 state。
    rebuilt: bool,
    /// 失败原因（写入报告的 `errors`）。
    error: Option<ErrorEntry>,
}

/// 加载所有 source（默认/旧 `None` 组 + 每个显式 source uid）的 cookie。
///
/// 单个 source 的路径解析、同步或读取失败都只记入 [`AllSourceCookies::errors`]，
/// 不影响其他 source；调用方按报告里的 `errors` 决定告警或退出码。
#[must_use]
pub fn load_all_source_cookies(loaded: &LoadedConfig, no_sync: bool) -> AllSourceCookies {
    let mut out = AllSourceCookies::default();
    out.known_sources.push(None);
    let load_group = |source: Option<&str>, target: String| -> GroupLoad {
        let options = match crate::cookie_sync::sync_options_for_source(loaded, source, false) {
            Ok(options) => options,
            Err(err) => {
                return GroupLoad {
                    group: None,
                    rebuilt: false,
                    error: Some(ErrorEntry { target, error: format!("{err:#}") }),
                };
            }
        };
        let rebuilt = if no_sync {
            false
        } else {
            match sync(&options) {
                Ok(outcome) => outcome.rebuilt,
                Err(err) => {
                    return GroupLoad {
                        group: None,
                        rebuilt: false,
                        error: Some(ErrorEntry { target, error: format!("{err:#}") }),
                    };
                }
            }
        };
        match read_state_cookies(&options.state_path) {
            Ok(cookies) => GroupLoad {
                group: Some(SourceCookieGroup {
                    cookie_source: source.map(str::to_string),
                    cookies,
                }),
                rebuilt,
                error: None,
            },
            Err(err) => GroupLoad {
                group: None,
                rebuilt: false,
                error: Some(ErrorEntry { target, error: format!("{err:#}") }),
            },
        }
    };
    let record = |out: &mut AllSourceCookies, loaded: GroupLoad| {
        out.rebuilt |= loaded.rebuilt;
        if let Some(group) = loaded.group {
            out.groups.push(group);
        }
        if let Some(error) = loaded.error {
            out.errors.push(error);
        }
    };
    record(&mut out, load_group(None, "state".to_string()));
    for status in crate::cookie_sync::collect_source_statuses(loaded, &crate::system::RealSystem) {
        out.known_sources.push(Some(status.id.clone()));
        record(&mut out, load_group(Some(&status.id), format!("state:{}", status.id)));
    }
    out
}

/// `inject_managed_sessions_all` 的输入参数。
pub struct ManagedInjectAllOpts<'a> {
    /// 当前活跃 session 列表。
    pub active_sessions: &'a [String],
    /// 各 source 的 Cookie 分组。
    pub groups: &'a [SourceCookieGroup],
    /// 所有已知 source key（含加载失败的）。
    pub known_sources: &'a [Option<String>],
    /// 查询 session 的 cdp-url。
    pub querier: &'a dyn SessionQuerier,
    /// 实际执行注入的注入器。
    pub injector: &'a dyn CookieInjector,
    /// 为 `true` 时只列出将注入的 session，不发 CDP。
    pub dry_run: bool,
}

/// 按每条 managed session 记录的 source key 选择对应 Cookie 分组注入。
pub async fn inject_managed_sessions_all(
    registry: &mut Registry,
    opts: &ManagedInjectAllOpts<'_>,
    report: &mut InjectReport,
) -> ManagedInjectResult {
    let pruned = registry.prune_inactive(opts.active_sessions);
    let names: Vec<String> = registry.entries().map(|(name, _)| name.clone()).collect();
    let mut result = ManagedInjectResult { pruned, would_inject: Vec::new() };
    for active in opts.active_sessions {
        if registry.get(active).is_none() {
            report
                .skipped
                .push(SkippedEntry { session: active.clone(), reason: "unregistered".to_string() });
        }
    }
    for name in names {
        let Some(entry) = registry.get(&name).cloned() else {
            continue;
        };
        if let Some(reason) = entry.skip_reason() {
            report.skipped.push(SkippedEntry { session: name, reason: reason.to_string() });
            continue;
        }
        let Some(group) =
            opts.groups.iter().find(|group| group.cookie_source == entry.cookie_source)
        else {
            let reason = if opts.known_sources.contains(&entry.cookie_source) {
                "source-unavailable"
            } else {
                "other-source"
            };
            report.skipped.push(SkippedEntry { session: name, reason: reason.to_string() });
            continue;
        };
        if opts.dry_run {
            result.would_inject.push(name);
            continue;
        }
        inject_session(opts.querier, &name, &group.cookies, opts.injector, report).await;
    }
    result
}

/// 对注册表中所有 managed session 注入一次：清理不活跃项，跳过 disabled / external。
///
/// 调用方负责持久化注册表（仅当 `pruned` 非空且不是 dry-run 时）。
pub async fn inject_managed_sessions(
    registry: &mut Registry,
    opts: &ManagedInjectOpts<'_>,
    report: &mut InjectReport,
) -> ManagedInjectResult {
    let pruned = registry.prune_inactive(opts.active_sessions);
    let names: Vec<String> = registry.entries().map(|(name, _)| name.clone()).collect();
    let mut result = ManagedInjectResult { pruned, would_inject: Vec::new() };
    for active in opts.active_sessions {
        if registry.get(active).is_none() {
            report
                .skipped
                .push(SkippedEntry { session: active.clone(), reason: "unregistered".to_string() });
        }
    }
    for name in names {
        let Some(entry) = registry.get(&name).cloned() else {
            continue;
        };
        if let Some(reason) = entry.skip_reason() {
            report.skipped.push(SkippedEntry { session: name, reason: reason.to_string() });
            continue;
        }
        if entry.cookie_source.as_deref() != opts.cookie_source
            && !(opts.legacy_matches_source && entry.cookie_source.is_none())
        {
            report.skipped.push(SkippedEntry { session: name, reason: "other-source".to_string() });
            continue;
        }
        if opts.dry_run {
            result.would_inject.push(name);
            continue;
        }
        inject_session(opts.querier, &name, opts.cookies, opts.injector, report).await;
    }
    result
}

/// 加载注册表并执行 `inject --all-managed`（不等待 sidecar 变化）。
///
/// # Errors
///
/// 读取 state / 注册表失败或列出活跃 session 失败时返回错误。
pub async fn inject_all_managed(
    loaded: &LoadedConfig,
    no_sync: bool,
    dry_run: bool,
    source: Option<&str>,
    querier: &dyn SessionQuerier,
    injector: &dyn CookieInjector,
) -> Result<InjectReport> {
    let store = RegistryStore::new(loaded.paths.registry_path());
    let mut registry = store.load()?;
    let active = querier.list_sessions().context("列出 agent-browser 活跃 session 失败")?;
    let mut report = InjectReport::default();
    let result = if let Some(source) = source {
        let cookies = load_state_cookies_for_source(loaded, no_sync, Some(source))?;
        let cookie_source = crate::cookie_sync::normalized_source_key(loaded, Some(source))?;
        // 升级前的旧 session 未记录 cookieSource（当时等价于默认 source）；显式指定当前默认
        // source 时它们仍然归属本 source，不能判成 other-source 漏注。
        let legacy_matches_source =
            crate::cookie_sync::default_source(loaded).as_deref() == Some(source);
        let opts = ManagedInjectOpts {
            active_sessions: &active,
            cookies: &cookies,
            cookie_source: cookie_source.as_deref(),
            legacy_matches_source,
            querier,
            injector,
            dry_run,
        };
        inject_managed_sessions(&mut registry, &opts, &mut report).await
    } else {
        let loaded_sources = load_all_source_cookies(loaded, no_sync);
        report.errors.extend(loaded_sources.errors.iter().cloned());
        let opts = ManagedInjectAllOpts {
            active_sessions: &active,
            groups: &loaded_sources.groups,
            known_sources: &loaded_sources.known_sources,
            querier,
            injector,
            dry_run,
        };
        inject_managed_sessions_all(&mut registry, &opts, &mut report).await
    };
    report.would_inject = result.would_inject;
    if !dry_run && !result.pruned.is_empty() {
        store.update(|registry| {
            registry.prune_inactive(&active);
            Ok(())
        })?;
    }
    Ok(report)
}
