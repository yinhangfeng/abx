//! `abx watch`：轮询 sidecar 变化并给活跃的 managed session 注入 cookie。

use std::time::{Duration, SystemTime};

use anyhow::Result;
use serde::Serialize;

use crate::agent_browser::SessionQuerier;
use crate::cdp::CookieInjector;
use crate::config::LoadedConfig;
use crate::inject::{
    ErrorEntry, InjectReport, ManagedInjectOpts, inject_managed_sessions, read_state_cookies,
};
use crate::registry::RegistryStore;
use crate::sync::{SyncOptions, sync, unix_now};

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

/// 执行一轮：刷新 state（按 mtime）→ 读注册表 → 取活跃 session → 只注入活跃 managed。
///
/// # Errors
///
/// 同步 state 失败或读取注册表失败时返回错误；单 session 失败只记入 `report.errors`。
pub async fn tick(
    loaded: &LoadedConfig,
    dry_run: bool,
    querier: &dyn SessionQuerier,
    injector: &dyn CookieInjector,
) -> Result<TickReport> {
    let sync_outcome = sync(&SyncOptions::from_loaded(loaded, false))?;
    let mut tick_report = TickReport {
        dry_run,
        state_rebuilt: sync_outcome.rebuilt,
        would_inject: Vec::new(),
        pruned: Vec::new(),
        report: InjectReport::default(),
    };
    let cookies = match read_state_cookies(loaded.state_path()) {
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
    let opts = ManagedInjectOpts {
        active_sessions: &active,
        cookies: &cookies,
        querier,
        injector,
        dry_run,
    };
    let result = inject_managed_sessions(&mut registry, &opts, &mut tick_report.report).await;
    tick_report.would_inject = result.would_inject;
    tick_report.pruned = result.pruned;
    if !dry_run && !tick_report.pruned.is_empty() {
        store.save(&registry)?;
    }
    if !dry_run && !tick_report.report.injected.is_empty() {
        let sessions = tick_report.report.injected.len();
        let cookies: usize = tick_report.report.injected.iter().map(|e| e.cookies).sum();
        let _ = crate::status::write_watch_state(&loaded.paths.cache_dir, sessions, cookies);
    }
    Ok(tick_report)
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
    querier: &dyn SessionQuerier,
    injector: &dyn CookieInjector,
) -> Result<()> {
    let interval = Duration::from_millis(interval_ms.max(MIN_INTERVAL_MS));
    let mut first = true;
    let mut last_mtime: Option<Option<SystemTime>> = None;
    loop {
        let current_mtime = std::fs::metadata(loaded.sidecar_db()).and_then(|m| m.modified()).ok();
        if first || last_mtime != Some(current_mtime) {
            first = false;
            last_mtime = Some(current_mtime);
            match tick(loaded, dry_run, querier, injector).await {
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
