//! `abx watch`：轮询 sidecar 变化并给活跃的 managed session 注入 cookie。

use std::time::{Duration, SystemTime};

use anyhow::Result;
use serde::Serialize;

use crate::agent_browser::SessionQuerier;
use crate::cdp::CookieInjector;
use crate::config::LoadedConfig;
use crate::inject::{
    ErrorEntry, InjectReport, ManagedInjectAllOpts, ManagedInjectOpts, inject_managed_sessions,
    inject_managed_sessions_all, load_all_source_cookies, read_state_cookies,
};
use crate::registry::RegistryStore;
use crate::sync::{sync, unix_now};

/// 最小轮询间隔（毫秒）。
pub const MIN_INTERVAL_MS: u64 = 500;

/// 一轮 watch tick 的结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TickReport {
    /// 是否 dry-run。
    pub dry_run: bool,
    /// 本轮是否重建了 state。
    pub state_rebuilt: bool,
    /// dry-run 时将被注入的 session 名。
    pub would_inject: Vec<String>,
    /// 本轮清理掉的不活跃注册项。
    pub pruned: Vec<String>,
    /// 注入 / 跳过 / 错误明细。
    #[serde(flatten)]
    pub report: InjectReport,
}

/// 执行一轮：刷新默认/各个 source 的 state → 读注册表 → 取活跃 session → 按 source 精确注入。
///
/// # Errors
///
/// 读取注册表或列出 session 失败时返回错误；单个 source 或 session 失败只记入 `report.errors`。
pub async fn tick(
    loaded: &LoadedConfig,
    dry_run: bool,
    querier: &dyn SessionQuerier,
    injector: &dyn CookieInjector,
) -> Result<TickReport> {
    tick_all(loaded, dry_run, querier, injector).await
}

async fn tick_all(
    loaded: &LoadedConfig,
    dry_run: bool,
    querier: &dyn SessionQuerier,
    injector: &dyn CookieInjector,
) -> Result<TickReport> {
    let loaded_sources = load_all_source_cookies(loaded, false);
    let mut tick_report = TickReport {
        dry_run,
        state_rebuilt: loaded_sources.rebuilt,
        would_inject: Vec::new(),
        pruned: Vec::new(),
        report: InjectReport::default(),
    };
    tick_report.report.errors.extend(loaded_sources.errors.iter().cloned());
    let store = RegistryStore::new(loaded.paths.registry_path());
    let mut registry = store.load()?;
    let active = match querier.list_sessions() {
        Ok(active) => active,
        Err(err) => {
            tick_report.report.errors.push(ErrorEntry {
                target: "agent-browser".to_string(),
                error: format!("{err:#}"),
            });
            return Ok(tick_report);
        }
    };
    let opts = ManagedInjectAllOpts {
        active_sessions: &active,
        groups: &loaded_sources.groups,
        known_sources: &loaded_sources.known_sources,
        querier,
        injector,
        dry_run,
    };
    let result = inject_managed_sessions_all(&mut registry, &opts, &mut tick_report.report).await;
    tick_report.would_inject = result.would_inject;
    tick_report.pruned = result.pruned;
    persist_and_record(loaded, &store, &active, &mut tick_report, dry_run)?;
    Ok(tick_report)
}

/// 带显式 source 选择的一轮 tick；`source=None` 走全部 source。
///
/// # Errors
///
/// 同 [`tick`]。
pub async fn tick_for_source(
    loaded: &LoadedConfig,
    source: Option<&str>,
    dry_run: bool,
    querier: &dyn SessionQuerier,
    injector: &dyn CookieInjector,
) -> Result<TickReport> {
    let Some(source) = source else {
        return tick_all(loaded, dry_run, querier, injector).await;
    };
    let options = crate::cookie_sync::sync_options_for_source(loaded, Some(source), false)?;
    let cookie_source = crate::cookie_sync::normalized_source_key(loaded, Some(source))?;
    let sync_outcome = sync(&options)?;
    let mut tick_report = TickReport {
        dry_run,
        state_rebuilt: sync_outcome.rebuilt,
        would_inject: Vec::new(),
        pruned: Vec::new(),
        report: InjectReport::default(),
    };
    let cookies = match read_state_cookies(&options.state_path) {
        Ok(cookies) => cookies,
        Err(err) => {
            tick_report
                .report
                .errors
                .push(ErrorEntry { target: "state".to_string(), error: format!("{err:#}") });
            return Ok(tick_report);
        }
    };
    let store = RegistryStore::new(loaded.paths.registry_path());
    let mut registry = store.load()?;
    let active = match querier.list_sessions() {
        Ok(active) => active,
        Err(err) => {
            tick_report.report.errors.push(ErrorEntry {
                target: "agent-browser".to_string(),
                error: format!("{err:#}"),
            });
            return Ok(tick_report);
        }
    };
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
    let result = inject_managed_sessions(&mut registry, &opts, &mut tick_report.report).await;
    tick_report.would_inject = result.would_inject;
    tick_report.pruned = result.pruned;
    persist_and_record(loaded, &store, &active, &mut tick_report, dry_run)?;
    Ok(tick_report)
}

fn persist_and_record(
    loaded: &LoadedConfig,
    store: &RegistryStore,
    active: &[String],
    tick_report: &mut TickReport,
    dry_run: bool,
) -> Result<()> {
    if !dry_run && !tick_report.pruned.is_empty() {
        store.update(|registry| {
            registry.prune_inactive(active);
            Ok(())
        })?;
    }
    if !dry_run && !tick_report.report.injected.is_empty() {
        let sessions = tick_report.report.injected.len();
        let cookies: usize = tick_report.report.injected.iter().map(|e| e.cookies).sum();
        let _ = crate::status::write_watch_state(&loaded.paths.cache_dir, sessions, cookies);
    }
    Ok(())
}

/// 常驻循环：首轮无条件 tick；之后仅在 sidecar mtime 变化时 tick。
///
/// # Errors
///
/// 仅在首次解析依赖失败之外不会返回错误（每轮错误写入报告继续运行）。
pub async fn run(
    loaded: &LoadedConfig,
    interval_ms: u64,
    dry_run: bool,
    json: bool,
    source: Option<&str>,
    querier: &dyn SessionQuerier,
    injector: &dyn CookieInjector,
) -> Result<()> {
    let interval = Duration::from_millis(interval_ms.max(MIN_INTERVAL_MS));
    let mut first = true;
    let mut last_mtimes: Option<Vec<(std::path::PathBuf, Option<SystemTime>)>> = None;
    loop {
        let mut watched: Vec<std::path::PathBuf> = Vec::new();
        if let Some(source) = source {
            watched.push(crate::cookie_sync::resolve_sidecar_path(loaded, Some(source))?);
        } else {
            watched.push(crate::cookie_sync::resolve_sidecar_path(loaded, None)?);
            for status in
                crate::cookie_sync::collect_source_statuses(loaded, &crate::system::RealSystem)
            {
                watched
                    .push(crate::cookie_sync::source_sidecar_path(&loaded.paths.home, &status.id));
            }
        }
        watched.sort();
        watched.dedup();
        let current_mtimes: Vec<(std::path::PathBuf, Option<SystemTime>)> = watched
            .into_iter()
            .map(|path| {
                let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                (path, mtime)
            })
            .collect();
        if first || last_mtimes.as_deref() != Some(current_mtimes.as_slice()) {
            first = false;
            last_mtimes = Some(current_mtimes);
            match tick_for_source(loaded, source, dry_run, querier, injector).await {
                Ok(report) => emit_report(&report, json),
                Err(err) => emit_error(&err, json),
            }
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            () = tokio::time::sleep(interval) => {}
        }
    }
    Ok(())
}

fn emit_report(report: &TickReport, json: bool) {
    if json {
        let envelope = serde_json::json!({ "ok": true, "data": report });
        println!("{envelope}");
        return;
    }
    let ts = unix_now();
    if report.dry_run {
        let names = if report.would_inject.is_empty() {
            "（无）".to_string()
        } else {
            report.would_inject.join(", ")
        };
        println!(
            "[{ts}] dry-run：将注入 {} 个 session：{names}；跳过 {} 个，错误 {} 个",
            report.would_inject.len(),
            report.report.skipped.len(),
            report.report.errors.len()
        );
    } else {
        println!(
            "[{ts}] {}；注入 {} 个 session，跳过 {} 个，清理 {} 个，错误 {} 个",
            if report.state_rebuilt { "state 已重建" } else { "state 无变化" },
            report.report.injected.len(),
            report.report.skipped.len(),
            report.pruned.len(),
            report.report.errors.len()
        );
    }
    for entry in &report.report.injected {
        if let Some(session) = &entry.session {
            println!("  - session `{session}`：注入 {} 条（{} 块）", entry.cookies, entry.chunks);
        }
    }
    for skipped in &report.report.skipped {
        println!("  - 跳过 `{}`（{}）", skipped.session, skipped.reason);
    }
    for error in &report.report.errors {
        eprintln!("  - 错误 [{}]: {}", error.target, error.error);
    }
}

fn emit_error(err: &anyhow::Error, json: bool) {
    let message = format!("{err:#}");
    if json {
        let envelope = serde_json::json!({ "ok": false, "error": message });
        println!("{envelope}");
    } else {
        eprintln!("[{ts}] abx watch: {message}", ts = unix_now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use abx_core::config::{Config, DomainRules};
    use abx_core::paths::Paths;
    use abx_core::registry::{Registry, SessionKind};
    use abx_core::state::StateCookie;
    use anyhow::anyhow;
    use rusqlite::Connection;
    use std::collections::HashMap;
    use std::future::Future;
    use std::path::Path;
    use std::pin::Pin;
    use std::sync::Mutex;

    use crate::cdp::InjectionReport;

    struct FakeQuerier {
        active: Vec<String>,
        urls: HashMap<String, String>,
        list_error: bool,
        bad_sessions: Vec<String>,
    }

    impl SessionQuerier for FakeQuerier {
        fn list_sessions(&self) -> Result<Vec<String>> {
            if self.list_error {
                return Err(anyhow!("session list 失败"));
            }
            Ok(self.active.clone())
        }

        fn cdp_url(&self, session: &str) -> Result<String> {
            if self.bad_sessions.iter().any(|s| s == session) {
                return Err(anyhow!("session `{session}` 不存在"));
            }
            self.urls.get(session).cloned().ok_or_else(|| anyhow!("no url for {session}"))
        }
    }

    #[derive(Default)]
    struct FakeInjector {
        calls: Mutex<Vec<(String, usize)>>,
        failing_targets: Vec<String>,
    }

    impl CookieInjector for FakeInjector {
        fn inject<'a>(
            &'a self,
            target: &'a str,
            cookies: &'a [StateCookie],
        ) -> Pin<Box<dyn Future<Output = Result<InjectionReport>> + Send + 'a>> {
            Box::pin(async move {
                if self.failing_targets.iter().any(|t| t == target) {
                    return Err(anyhow!("注入失败: {target}"));
                }
                self.calls.lock().unwrap().push((target.to_string(), cookies.len()));
                Ok(InjectionReport { total: cookies.len(), chunks: 1, errors: Vec::new() })
            })
        }
    }

    fn create_sidecar(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE cookies (
                host_key TEXT, name TEXT, value TEXT, path TEXT,
                expires_utc INTEGER, is_secure INTEGER, is_httponly INTEGER,
                last_access_utc INTEGER, has_expires INTEGER, is_persistent INTEGER, samesite INTEGER
            );",
        )
        .unwrap();
        for i in 0..2 {
            conn.execute(
                "INSERT INTO cookies (host_key, name, value, path, expires_utc, is_secure, \
                 is_httponly, last_access_utc, has_expires, is_persistent, samesite) \
                 VALUES ('.example.com', ?1, 'v', '/', 0, 1, 0, ?2, 0, 0, 1)",
                rusqlite::params![format!("c{i}"), i],
            )
            .unwrap();
        }
    }

    fn setup() -> (tempfile::TempDir, LoadedConfig, RegistryStore) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let paths = Paths::resolve(home, |_| None);
        create_sidecar(&paths.sidecar_db);
        let loaded = LoadedConfig {
            config: Config::default(),
            paths,
            rules: DomainRules::default(),
            max_cookies: 3000,
        };
        let store = RegistryStore::new(loaded.paths.registry_path());
        let mut registry = Registry::new();
        registry.set("s1", SessionKind::Managed, true, 1);
        registry.set("s2", SessionKind::Managed, true, 1);
        registry.set("off", SessionKind::Managed, false, 1);
        registry.set("ext", SessionKind::External, false, 1);
        registry.set("ghost", SessionKind::Managed, true, 1);
        store.save(&registry).unwrap();
        (dir, loaded, store)
    }

    fn make_querier() -> FakeQuerier {
        FakeQuerier {
            active: vec!["s1".into(), "s2".into(), "off".into(), "ext".into()],
            urls: [
                ("s1".to_string(), "ws://s1".to_string()),
                ("s2".to_string(), "ws://s2".to_string()),
            ]
            .into_iter()
            .collect(),
            list_error: false,
            bad_sessions: Vec::new(),
        }
    }

    #[tokio::test]
    async fn tick_injects_only_active_injectable_managed_sessions() {
        let (_dir, loaded, store) = setup();
        let querier = make_querier();
        let injector = FakeInjector::default();
        let report = tick(&loaded, false, &querier, &injector).await.unwrap();
        assert!(report.state_rebuilt);
        assert_eq!(report.report.injected.len(), 2);
        let sessions: Vec<&str> =
            report.report.injected.iter().filter_map(|e| e.session.as_deref()).collect();
        assert_eq!(sessions, vec!["s1", "s2"]);
        assert_eq!(report.report.skipped.len(), 2);
        assert!(report.report.skipped.iter().any(|s| s.session == "off" && s.reason == "disabled"));
        assert!(report.report.skipped.iter().any(|s| s.session == "ext" && s.reason == "external"));
        assert_eq!(report.pruned, vec!["ghost".to_string()]);
        assert_eq!(report.report.errors.len(), 0);
        let calls = injector.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], ("ws://s1".to_string(), 2));
        // ghost 已从注册表文件清理
        let reloaded = store.load().unwrap();
        assert!(reloaded.get("ghost").is_none());
        assert_eq!(reloaded.len(), 4);
    }

    #[tokio::test]
    async fn single_session_injection_failure_does_not_affect_others() {
        let (_dir, loaded, _store) = setup();
        let querier = make_querier();
        let injector =
            FakeInjector { failing_targets: vec!["ws://s1".into()], ..FakeInjector::default() };
        let report = tick(&loaded, false, &querier, &injector).await.unwrap();
        assert_eq!(report.report.injected.len(), 1);
        assert_eq!(report.report.injected[0].session.as_deref(), Some("s2"));
        assert_eq!(report.report.errors.len(), 1);
        assert_eq!(report.report.errors[0].target, "session:s1");
    }

    #[tokio::test]
    async fn cdp_url_lookup_failure_is_recorded_per_session() {
        let (_dir, loaded, _store) = setup();
        let mut querier = make_querier();
        querier.bad_sessions = vec!["s1".into()];
        let injector = FakeInjector::default();
        let report = tick(&loaded, false, &querier, &injector).await.unwrap();
        assert_eq!(report.report.injected.len(), 1);
        assert_eq!(report.report.errors.len(), 1);
        assert!(report.report.errors[0].error.contains("s1"));
        assert_eq!(injector.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn dry_run_lists_targets_without_injecting_or_saving_registry() {
        let (_dir, loaded, store) = setup();
        let querier = make_querier();
        let injector = FakeInjector::default();
        let report = tick(&loaded, true, &querier, &injector).await.unwrap();
        assert!(report.dry_run);
        assert_eq!(report.would_inject, vec!["s1".to_string(), "s2".to_string()]);
        assert_eq!(report.report.injected.len(), 0);
        assert!(injector.calls.lock().unwrap().is_empty());
        assert_eq!(report.pruned, vec!["ghost".to_string()]);
        // dry-run 不落盘
        assert!(store.load().unwrap().get("ghost").is_some());
    }

    #[tokio::test]
    async fn dry_run_lists_unregistered_active_sessions_as_skipped() {
        let (_dir, loaded, _store) = setup();
        let mut querier = make_querier();
        querier.active.push("newbie".into());
        let injector = FakeInjector::default();
        let report = tick(&loaded, true, &querier, &injector).await.unwrap();
        assert_eq!(report.would_inject, vec!["s1".to_string(), "s2".to_string()]);
        assert!(
            report
                .report
                .skipped
                .iter()
                .any(|s| s.session == "newbie" && s.reason == "unregistered")
        );
        assert!(injector.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn source_scoped_watch_only_injects_sessions_for_that_source() {
        let (_dir, mut loaded, store) = setup();
        let home = loaded.paths.home.clone();
        create_sidecar(&crate::cookie_sync::source_sidecar_path(&home, "mac-1"));
        create_sidecar(&crate::cookie_sync::source_sidecar_path(&home, "mac-2"));
        crate::cookie_sync::set_default_source_if_absent(&home, "mac-1").unwrap();
        loaded.rules = DomainRules::default();
        let mut registry = store.load().unwrap();
        registry.set_with_source("s3", SessionKind::Managed, true, Some("mac-2"), 1);
        registry.set_with_source("mac-session", SessionKind::Managed, true, Some("mac-2"), 1);
        store.save(&registry).unwrap();

        let mut querier = make_querier();
        querier.active.push("s3".into());
        querier.active.push("mac-session".into());
        querier.urls.insert("s3".to_string(), "ws://s3".to_string());
        querier.urls.insert("mac-session".to_string(), "ws://mac-session".to_string());

        // 默认 watcher 监听所有 source：默认/旧 session 与各显式 uid session 都按所属分组注入。
        let injector = FakeInjector::default();
        let report = tick(&loaded, false, &querier, &injector).await.unwrap();
        let mut sessions: Vec<&str> =
            report.report.injected.iter().filter_map(|e| e.session.as_deref()).collect();
        sessions.sort_unstable();
        assert_eq!(sessions, vec!["mac-session", "s1", "s2", "s3"]);
        assert!(report.report.skipped.iter().all(|s| s.reason != "other-source"));

        // --source mac-2 的 watcher 只注入归属 mac-2 的 session。
        let injector = FakeInjector::default();
        let report =
            tick_for_source(&loaded, Some("mac-2"), false, &querier, &injector).await.unwrap();
        let sessions: Vec<&str> =
            report.report.injected.iter().filter_map(|e| e.session.as_deref()).collect();
        assert_eq!(sessions, vec!["mac-session", "s3"]);
        assert!(
            report.report.skipped.iter().any(|s| s.session == "s1" && s.reason == "other-source")
        );

        // --source <当前默认 uid> 时，升级前未记录 cookieSource 的旧 session（s1/s2）仍归属
        // 该 source：它们用的是 `<cache>/state.json`，正是该 source 的快照。
        let injector = FakeInjector::default();
        let report =
            tick_for_source(&loaded, Some("mac-1"), false, &querier, &injector).await.unwrap();
        let mut sessions: Vec<&str> =
            report.report.injected.iter().filter_map(|e| e.session.as_deref()).collect();
        sessions.sort_unstable();
        assert_eq!(sessions, vec!["s1", "s2"], "{:?}", report.report.skipped);
        assert!(
            report.report.skipped.iter().any(|s| s.session == "s3" && s.reason == "other-source")
        );
    }

    #[tokio::test]
    async fn explicit_source_sessions_are_not_affected_by_default_source_pointer_change() {
        let (_dir, mut loaded, store) = setup();
        let home = loaded.paths.home.clone();
        // 默认 source 是 mac-1；mac-2 单独存在。
        create_sidecar(&crate::cookie_sync::source_sidecar_path(&home, "mac-1"));
        create_sidecar(&crate::cookie_sync::source_sidecar_path(&home, "mac-2"));
        crate::cookie_sync::set_default_source_if_absent(&home, "mac-1").unwrap();
        loaded.rules = DomainRules::default();
        let mut registry = store.load().unwrap();
        // legacy 未指定 source 的 session 归属 None；显式 mac-1 必须保留稳定 uid。
        registry.set_with_source("mac-session", SessionKind::Managed, true, Some("mac-1"), 1);
        store.save(&registry).unwrap();

        let mut querier = make_querier();
        querier.active.push("mac-session".into());
        querier.urls.insert("mac-session".to_string(), "ws://mac-session".to_string());

        let injector = FakeInjector::default();
        tick(&loaded, false, &querier, &injector).await.unwrap();
        let calls = injector.calls.lock().unwrap().clone();
        assert_eq!(calls.iter().find(|(t, _)| t == "ws://mac-session").unwrap().1, 2);

        // 改变默认 source 指针后，显式 mac-1 session 仍只拿 mac-1 的 state。
        std::fs::write(crate::cookie_sync::default_source_path(&home), "mac-2\n").unwrap();
        let injector = FakeInjector::default();
        tick(&loaded, false, &querier, &injector).await.unwrap();
        let calls = injector.calls.lock().unwrap().clone();
        assert_eq!(calls.iter().find(|(t, _)| t == "ws://mac-session").unwrap().1, 2);
        // mac-1 的 state 路径始终是稳定 uid 路径，而不是默认 state.json。
        assert!(home.join(".cache/abx/states/mac-1.json").exists());
        assert_eq!(
            crate::cookie_sync::resolve_state_path(&loaded, Some("mac-1")).unwrap(),
            home.join(".cache/abx/states/mac-1.json")
        );
    }

    #[tokio::test]
    async fn session_list_failure_is_reported_and_skips_injection() {
        let (_dir, loaded, store) = setup();
        let mut querier = make_querier();
        querier.list_error = true;
        let injector = FakeInjector::default();
        let report = tick(&loaded, false, &querier, &injector).await.unwrap();
        assert_eq!(report.report.injected.len(), 0);
        assert_eq!(report.report.errors.len(), 1);
        assert_eq!(report.report.errors[0].target, "agent-browser");
        assert!(injector.calls.lock().unwrap().is_empty());
        // 不清注册表
        assert!(store.load().unwrap().get("ghost").is_some());
    }
}
