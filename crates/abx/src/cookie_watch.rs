//! Cookie source 后台 watcher：事件驱动地检测 Chrome Cookies 变化，并按目标推送快照。
//!
//! 设计对齐 agentcookie 的 watcher：监听 Cookies 父目录（Chrome 使用 rename-on-write）、
//! 500ms debounce、30 秒最小推送间隔、30 秒 baseline、启动即推、每目标指数退避。
//! 与 agentcookie 的差异是 baseline 只做“检查 + 补发”，不做无条件全量推送；abx sink
//! 每次只写 sidecar，不需要像 agentcookie 那样通过全量 push 重建 pull cache。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use abx_core::config::{Config, CookieSyncMode, NodePeer, NodeRole};
use anyhow::{Context, Result, anyhow};
use notify::{RecursiveMode, Watcher};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};

use crate::cookie_sync::{
    CookieSourceStateKind, ExportedCookie, KEYCHAIN_AUTH_HINT, export_local_cookies,
    push_snapshot_to_with_legacy, read_cookie_source_state, record_cookie_source_auth_required,
    record_cookie_source_error, record_cookie_source_success, validate_source_id,
};
use crate::sync::unix_now;
use crate::templates::DEFAULT_CHROME_DB_REL;

const DEBOUNCE: Duration = Duration::from_millis(500);
const MIN_PUSH_INTERVAL: Duration = Duration::from_secs(30);
const BASELINE_TICK: Duration = Duration::from_secs(30);
const FALLBACK_POLL: Duration = Duration::from_secs(3);
const PUSH_TIMEOUT: Duration = Duration::from_secs(60);
const BACKOFF_BASE: Duration = Duration::from_secs(30);
const BACKOFF_MAX: Duration = Duration::from_secs(30 * 60);

/// watcher 的节流参数；默认值对齐 agentcookie，可用环境变量调低便于调试。
#[derive(Debug, Clone, Copy)]
struct WatchSettings {
    debounce: Duration,
    min_push_interval: Duration,
    baseline_tick: Duration,
    fallback_poll: Duration,
}

impl Default for WatchSettings {
    fn default() -> Self {
        Self {
            debounce: DEBOUNCE,
            min_push_interval: MIN_PUSH_INTERVAL,
            baseline_tick: BASELINE_TICK,
            fallback_poll: FALLBACK_POLL,
        }
    }
}

impl WatchSettings {
    fn from_env() -> Self {
        let defaults = Self::default();
        Self {
            debounce: env_duration_ms("ABX_COOKIE_DEBOUNCE_MS", defaults.debounce),
            min_push_interval: env_duration_secs(
                "ABX_COOKIE_MIN_PUSH_SECS",
                defaults.min_push_interval,
            ),
            baseline_tick: env_duration_secs("ABX_COOKIE_BASELINE_SECS", defaults.baseline_tick),
            fallback_poll: env_duration_secs("ABX_COOKIE_FALLBACK_SECS", defaults.fallback_poll),
        }
    }
}

fn env_duration_secs(name: &str, default: Duration) -> Duration {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .map_or(default, Duration::from_secs)
}

fn env_duration_ms(name: &str, default: Duration) -> Duration {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .map_or(default, Duration::from_millis)
}

/// source worker 完成一次补拉后的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshOutcome {
    /// 快照 cookie 条数。
    pub cookies: usize,
    /// 快照生成时间（Unix 秒）。
    pub generated_at: i64,
}

/// source 节点处理补拉请求所需的对端信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshRequest {
    /// 发起节点稳定 uid。
    pub requester_uid: String,
    /// 发起节点显示名（旧 peer 配置兼容）。
    pub requester_node_id: String,
    /// 转发该请求的 hub 稳定 uid。
    pub hub_uid: String,
}

enum SourceCommand {
    Refresh { request: RefreshRequest, reply: oneshot::Sender<Result<RefreshOutcome, String>> },
}

/// source worker 的句柄；可克隆给 node/hub 的控制连接。
#[derive(Clone)]
pub struct SourceWorkerHandle {
    tx: mpsc::Sender<SourceCommand>,
}

impl SourceWorkerHandle {
    /// 请求 source 立即向指定对端补推一次快照。
    ///
    /// # Errors
    ///
    /// worker 已退出、请求超时或 source 拒绝/推送失败时返回错误。
    pub async fn request_refresh(&self, request: RefreshRequest) -> Result<RefreshOutcome> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(SourceCommand::Refresh { request, reply })
            .await
            .map_err(|_| anyhow!("cookie source worker 已退出"))?;
        let result = tokio::time::timeout(PUSH_TIMEOUT, rx)
            .await
            .context("等待 cookie source 补推超时")?
            .context("cookie source worker 未返回结果")?;
        result.map_err(anyhow::Error::msg)
    }
}

/// 启动 source watcher（常驻任务），返回可用于补拉的控制句柄。
#[must_use]
pub fn spawn_source_worker(home: PathBuf, config_path: PathBuf) -> SourceWorkerHandle {
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(run_source_worker(home, config_path, rx));
    SourceWorkerHandle { tx }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    name: String,
    hub_uid: String,
    hub_name: String,
    hub_address: String,
    token: String,
    identity: String,
}

impl Target {
    fn signature(&self, snapshot_hash: &str) -> String {
        format!("{}|{}|{}|{snapshot_hash}", self.hub_address, self.token, self.identity)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileSignature {
    modified: Option<SystemTime>,
    len: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct DbSignature {
    cookies: Option<FileSignature>,
    wal: Option<FileSignature>,
    journal: Option<FileSignature>,
    shm: Option<FileSignature>,
}

impl DbSignature {
    fn is_empty(self) -> bool {
        self.cookies.is_none() && self.wal.is_none() && self.journal.is_none() && self.shm.is_none()
    }
}

#[derive(Default)]
struct Cache {
    db_signature: Option<DbSignature>,
    snapshot: Option<Vec<ExportedCookie>>,
    snapshot_hash: String,
    exported_at: Option<i64>,
    retry_export: bool,
}

#[derive(Default)]
struct TargetState {
    pushed_signature: Option<String>,
    failures: u32,
    next_attempt: Option<tokio::time::Instant>,
}

struct CycleReport {
    attempted_push: bool,
    refresh: Option<RefreshOutcome>,
}

#[expect(
    clippy::too_many_lines,
    reason = "watcher 的启动、baseline、fs 事件、fallback 与补拉命令在同一 select 中，拆开会增加状态共享成本"
)]
async fn run_source_worker(
    home: PathBuf,
    config_path: PathBuf,
    mut commands: mpsc::Receiver<SourceCommand>,
) {
    // 非 source 节点不启动 watcher，避免每个 baseline 都报“不是 cookie source”。
    if let Ok(text) = std::fs::read_to_string(&config_path)
        && let Ok(cfg) = Config::parse(&text)
        && cfg.node.cookie_sync != CookieSyncMode::Source
    {
        return;
    }
    let settings = WatchSettings::from_env();
    let mut cache = Cache::default();
    let mut states: BTreeMap<String, TargetState> = BTreeMap::new();
    let mut last_push_at: Option<tokio::time::Instant> = None;
    let mut last_error_log: Option<tokio::time::Instant> = None;

    // 启动即推：不等待第一个 fs 事件或 baseline。
    match run_cycle(&home, &config_path, &mut cache, &mut states, None, true).await {
        Ok(report) => {
            if report.attempted_push {
                last_push_at = Some(tokio::time::Instant::now());
            }
        }
        Err(err) => {
            log_worker_error(&err, &mut last_error_log);
        }
    }

    let (fs_tx, mut fs_rx) = mpsc::unbounded_channel();
    let mut watcher = start_watcher(&home, fs_tx.clone());
    if watcher.is_none() {
        crate::tunnel::log(
            "cookie-source",
            &format!(
                "文件事件监听不可用，降级为 {} 秒轮询（baseline 仍保留）",
                settings.fallback_poll.as_secs()
            ),
        );
    }
    let mut baseline = tokio::time::interval(settings.baseline_tick);
    baseline.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    baseline.tick().await;
    let mut fallback = tokio::time::interval(settings.fallback_poll);
    fallback.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    fallback.tick().await;

    loop {
        tokio::select! {
            command = commands.recv() => {
                let Some(SourceCommand::Refresh { request, reply }) = command else { break };
                let result = match run_cycle(
                    &home,
                    &config_path,
                    &mut cache,
                    &mut states,
                    Some(&request),
                    true,
                )
                .await
                {
                    Ok(report) => report.refresh.ok_or_else(|| "source 未返回补拉结果".to_string()),
                    Err(err) => Err(format!("{err:#}")),
                };
                if result.is_ok() {
                    last_push_at = Some(tokio::time::Instant::now());
                }
                let _ = reply.send(result);
            }
            _ = baseline.tick() => {
                // baseline 每次都检查 DB 签名与失败退避，兜住 watcher 漏掉的事件。
                match run_cycle(&home, &config_path, &mut cache, &mut states, None, false).await {
                    Ok(report) => {
                        if report.attempted_push {
                            last_push_at = Some(tokio::time::Instant::now());
                        }
                    }
                    Err(err) => log_worker_error(&err, &mut last_error_log),
                }
            }
            Some(()) = fs_rx.recv() => {
                debounce_events(&mut fs_rx, settings.debounce).await;
                // 最小推送间隔未到：留给 baseline 处理，避免 Chrome 连续写触发风暴。
                if last_push_at.is_some_and(|at| at.elapsed() < settings.min_push_interval) {
                    continue;
                }
                match run_cycle(&home, &config_path, &mut cache, &mut states, None, false).await {
                    Ok(report) => {
                        if report.attempted_push {
                            last_push_at = Some(tokio::time::Instant::now());
                        }
                    }
                    Err(err) => log_worker_error(&err, &mut last_error_log),
                }
            }
            _ = fallback.tick(), if watcher.is_none() => {
                match run_cycle(&home, &config_path, &mut cache, &mut states, None, false).await {
                    Ok(report) => {
                        if report.attempted_push {
                            last_push_at = Some(tokio::time::Instant::now());
                        }
                    }
                    Err(err) => log_worker_error(&err, &mut last_error_log),
                }
            }
        }
        // watcher 可能在运行中失效；每轮 baseline 尝试恢复一次。
        if watcher.is_none() {
            watcher = start_watcher(&home, fs_tx.clone());
        }
    }
}

fn log_worker_error(err: &anyhow::Error, last_error_log: &mut Option<tokio::time::Instant>) {
    let should_log = last_error_log.is_none_or(|at| at.elapsed() >= Duration::from_secs(30));
    if !should_log {
        return;
    }
    let message = if crate::cookie_sync::is_keychain_auth_error(err) {
        format!("需要钥匙串授权，后台导出已暂停: {err:#}（{KEYCHAIN_AUTH_HINT}）")
    } else {
        format!("同步失败: {err:#}")
    };
    crate::tunnel::log("cookie-source", &message);
    *last_error_log = Some(tokio::time::Instant::now());
}

async fn debounce_events(rx: &mut mpsc::UnboundedReceiver<()>, debounce: Duration) {
    while let Ok(Some(())) = tokio::time::timeout(debounce, rx.recv()).await {}
}

fn start_watcher(home: &Path, tx: mpsc::UnboundedSender<()>) -> Option<notify::RecommendedWatcher> {
    let db = home.join(DEFAULT_CHROME_DB_REL);
    let dir = db.parent()?.to_path_buf();
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        let Ok(event) = result else { return };
        let relevant = event.paths.iter().any(|path| {
            path.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
                matches!(name, "Cookies" | "Cookies-wal" | "Cookies-journal" | "Cookies-shm")
            })
        });
        if relevant {
            let _ = tx.send(());
        }
    })
    .ok()?;
    watcher.watch(&dir, RecursiveMode::NonRecursive).ok()?;
    Some(watcher)
}

#[expect(
    clippy::too_many_lines,
    reason = "run_cycle 需要把配置、DB 签名、导出、目标退避与补拉结果放在同一次判定中"
)]
async fn run_cycle(
    home: &Path,
    config_path: &Path,
    cache: &mut Cache,
    states: &mut BTreeMap<String, TargetState>,
    refresh: Option<&RefreshRequest>,
    force_all: bool,
) -> Result<CycleReport> {
    let text = std::fs::read_to_string(config_path)
        .with_context(|| format!("读取配置失败: {}", config_path.display()))?;
    let cfg = Config::parse(&text).map_err(|err| anyhow!("{err}"))?;
    if cfg.node.cookie_sync != CookieSyncMode::Source {
        *cache = Cache::default();
        states.clear();
        return refresh.map_or(Ok(CycleReport { attempted_push: false, refresh: None }), |_| {
            Err(anyhow!("目标节点不是 cookie source"))
        });
    }
    let targets = load_targets(&cfg)?;
    if targets.is_empty() {
        *cache = Cache::default();
        states.clear();
        return refresh.map_or(Ok(CycleReport { attempted_push: false, refresh: None }), |_| {
            Err(anyhow!("source 没有启用 send_cookie 的对端"))
        });
    }
    let refresh_target =
        refresh.map(|request| find_refresh_target(&targets, request)).transpose()?;
    let source_id = cfg
        .node
        .resolved_uid()
        .ok_or_else(|| anyhow!("节点缺少 uid，无法作为 cookie source 推送"))?;
    validate_source_id(&source_id)?;
    let cache_dir = source_cache_dir(home);
    if read_cookie_source_state(&cache_dir)
        .is_some_and(|state| state.status == CookieSourceStateKind::NeedsAuthorization)
    {
        return Err(anyhow!("source 需要钥匙串授权（{KEYCHAIN_AUTH_HINT}）"));
    }

    let signature = db_signature(home);
    let needs_export = force_all
        || cache.retry_export
        || cache.snapshot.is_none()
        || cache.db_signature != Some(signature);
    if needs_export {
        if signature.is_empty() && cache.snapshot.is_none() {
            return Err(anyhow!(
                "未找到 Chrome Cookies 数据库: {}",
                home.join(DEFAULT_CHROME_DB_REL).display()
            ));
        }
        match export_local_cookies(home).await {
            Ok(cookies) => {
                let json = serde_json::to_vec(&cookies).context("序列化导出 cookie 失败")?;
                cache.snapshot_hash = hex_encode(&Sha256::digest(&json));
                cache.snapshot = Some(cookies);
                cache.db_signature = Some(signature);
                cache.exported_at = Some(unix_now());
                cache.retry_export = false;
                let _ = record_cookie_source_success(&cache_dir);
                // export 期间数据库又变了：下一轮再导一次，避免长期落后。
                if db_signature(home) != signature {
                    cache.retry_export = true;
                }
            }
            Err(err) => {
                cache.retry_export = true;
                let message = format!("{err:#}");
                if crate::cookie_sync::is_keychain_auth_error(&err) {
                    let _ = record_cookie_source_auth_required(&cache_dir, &message);
                } else {
                    let _ = record_cookie_source_error(&cache_dir, &message);
                }
                return Err(err);
            }
        }
    }
    let Some(cookies) = cache.snapshot.as_ref() else {
        return Ok(CycleReport { attempted_push: false, refresh: None });
    };
    let generated_at = cache.exported_at.unwrap_or_else(unix_now);
    let legacy_source_id =
        cfg.node.id.as_deref().map(str::trim).filter(|id| !id.is_empty() && *id != source_id);

    let mut attempted_push = false;
    let mut refresh_outcome = None;
    let mut seen = BTreeSet::new();
    for target in &targets {
        seen.insert(target.name.clone());
        if let Some(requested) = refresh_target
            && target.name != requested.name
        {
            continue;
        }
        let state = states.entry(target.name.clone()).or_default();
        if refresh_target.is_none() && !force_all {
            if state.next_attempt.is_some_and(|at| at > tokio::time::Instant::now()) {
                continue;
            }
            let signature = target.signature(&cache.snapshot_hash);
            if state.pushed_signature.as_deref() == Some(signature.as_str()) {
                continue;
            }
        }
        attempted_push = true;
        let hub_addr = match tokio::time::timeout(
            Duration::from_secs(5),
            crate::tunnel::resolve_socket_addr(&target.hub_address),
        )
        .await
        {
            Ok(Ok(addr)) => addr,
            Ok(Err(err)) => {
                mark_failure(state);
                crate::tunnel::log(
                    "cookie-source",
                    &format!(
                        "解析 hub `{}` 地址 `{}` 失败（跳过 `{}`）: {err:#}",
                        target.hub_name, target.hub_address, target.name
                    ),
                );
                if refresh_target.is_some() {
                    return Err(anyhow!("解析 hub 地址失败: {err:#}"));
                }
                continue;
            }
            Err(_) => {
                mark_failure(state);
                if refresh_target.is_some() {
                    return Err(anyhow!("解析 hub 地址超时"));
                }
                continue;
            }
        };
        match push_snapshot_to_with_legacy(
            hub_addr,
            &target.token,
            &target.identity,
            abx_core::config::COOKIE_SINK_PORT,
            &source_id,
            legacy_source_id,
            cookies,
        )
        .await
        {
            Ok(is_default) => {
                state.pushed_signature = Some(target.signature(&cache.snapshot_hash));
                state.failures = 0;
                state.next_attempt = None;
                crate::tunnel::log(
                    "cookie-source",
                    &format!(
                        "已推送 {} 条 cookie → `{}`（{}@{}）{}",
                        cookies.len(),
                        target.name,
                        target.identity,
                        target.hub_name,
                        if is_default { "，sink 默认 source" } else { "" }
                    ),
                );
                if refresh_target.is_some() {
                    refresh_outcome = Some(RefreshOutcome { cookies: cookies.len(), generated_at });
                }
            }
            Err(err) => {
                mark_failure(state);
                crate::tunnel::log(
                    "cookie-source",
                    &format!(
                        "推送到 `{}`（{}@{}）失败: {err:#}",
                        target.name, target.identity, target.hub_name
                    ),
                );
                if refresh_target.is_some() {
                    return Err(anyhow!("推送 cookie 快照失败: {err:#}"));
                }
            }
        }
    }
    states.retain(|name, _| seen.contains(name));
    Ok(CycleReport { attempted_push, refresh: refresh_outcome })
}

fn mark_failure(state: &mut TargetState) {
    state.pushed_signature = None;
    state.failures = state.failures.saturating_add(1);
    let exponent = state.failures.saturating_sub(1).min(6);
    let delay = BACKOFF_BASE.saturating_mul(1_u32 << exponent).min(BACKOFF_MAX);
    state.next_attempt = Some(tokio::time::Instant::now() + delay);
}

fn find_refresh_target<'a>(targets: &'a [Target], request: &RefreshRequest) -> Result<&'a Target> {
    let mut matches = targets.iter().filter(|target| {
        target.hub_uid == request.hub_uid
            && (target.identity == request.requester_uid
                || target.identity == request.requester_node_id)
    });
    let Some(target) = matches.next() else {
        return Err(anyhow!(
            "source 未授权该节点拉取 Cookie：请在 source 上执行 `abx node peer set <peer> --send-cookie on`"
        ));
    };
    if matches.next().is_some() {
        return Err(anyhow!("多个 peer 匹配请求方，无法确定补拉目标"));
    }
    Ok(target)
}

fn load_targets(cfg: &Config) -> Result<Vec<Target>> {
    let hub_uplink =
        if cfg.node.role == Some(NodeRole::Hub) && cfg.node.cookie_sync == CookieSyncMode::Source {
            crate::node_client::resolve_uplinks(&cfg.node)
                .map_err(|err| anyhow!("hub cookie source 路由解析失败: {err}"))?
                .into_iter()
                .next()
        } else {
            None
        };
    let mut targets = Vec::new();
    for peer in cfg.node.peers.iter().filter(|peer| peer.enabled && peer.send_cookie) {
        if let Some(uplink) = &hub_uplink {
            if uplink.token.trim().is_empty() {
                continue;
            }
            targets.push(Target {
                name: peer.name.clone(),
                hub_uid: uplink.uid.clone(),
                hub_name: uplink.name.clone(),
                hub_address: uplink.address.clone(),
                token: uplink.token.clone(),
                identity: peer_target_identity(peer, &uplink.uid),
            });
            continue;
        }
        let Some(hub) = cfg.node.hub_for_peer(&peer.hub) else { continue };
        let token = hub.network_token.trim();
        if token.is_empty() {
            continue;
        }
        targets.push(Target {
            name: peer.name.clone(),
            hub_uid: hub.canonical_id().to_string(),
            hub_name: hub.display_name().to_string(),
            hub_address: hub.address.clone(),
            token: token.to_string(),
            identity: peer_target_identity(peer, hub.canonical_id()),
        });
    }
    Ok(targets)
}

fn peer_target_identity(peer: &NodePeer, hub_uid: &str) -> String {
    abx_core::config::peer_target_identity(peer, hub_uid).to_string()
}

fn source_cache_dir(home: &Path) -> PathBuf {
    abx_core::paths::Paths::resolve(home, |key| std::env::var(key).ok()).cache_dir
}

fn db_signature(home: &Path) -> DbSignature {
    let db = home.join(DEFAULT_CHROME_DB_REL);
    DbSignature {
        cookies: file_signature(&db),
        wal: file_signature(&db.with_file_name("Cookies-wal")),
        journal: file_signature(&db.with_file_name("Cookies-journal")),
        shm: file_signature(&db.with_file_name("Cookies-shm")),
    }
}

fn file_signature(path: &Path) -> Option<FileSignature> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(FileSignature { modified: metadata.modified().ok(), len: metadata.len() })
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_caps() {
        let mut state = TargetState::default();
        for expected in [30u64, 60, 120, 240] {
            mark_failure(&mut state);
            let at = state.next_attempt.unwrap();
            let now = tokio::time::Instant::now();
            let secs = at.saturating_duration_since(now).as_secs();
            assert!(secs >= expected.saturating_sub(1) && secs <= expected + 1);
        }
        for _ in 0..10 {
            mark_failure(&mut state);
        }
        let at = state.next_attempt.unwrap();
        let secs = at.saturating_duration_since(tokio::time::Instant::now()).as_secs();
        assert!(secs <= BACKOFF_MAX.as_secs() + 1);
    }

    fn source_config(peer_uid: &str) -> Config {
        Config::parse(&format!(
            r#"
[node]
id = "source"
uid = "u-source"
cookie_sync = "source"
network_token = "t"

[[node.hubs]]
name = "hub"
uid = "u-hub"
address = "127.0.0.1:7940"
network_token = "t"

[[node.peers]]
name = "sink"
hub = "u-hub"
node_id = "sink-node"
node_uid = "{peer_uid}"
send_cookie = true
"#
        ))
        .unwrap()
    }

    #[test]
    fn refresh_target_matches_requester_uid_or_display_name() {
        let cfg = source_config("u-sink");
        let targets = load_targets(&cfg).unwrap();
        let by_uid = RefreshRequest {
            requester_uid: "u-sink".to_string(),
            requester_node_id: "renamed-sink".to_string(),
            hub_uid: "u-hub".to_string(),
        };
        assert_eq!(find_refresh_target(&targets, &by_uid).unwrap().name, "sink");

        let legacy = source_config("");
        let targets = load_targets(&legacy).unwrap();
        let by_display = RefreshRequest {
            requester_uid: "u-sink".to_string(),
            requester_node_id: "sink-node".to_string(),
            hub_uid: "u-hub".to_string(),
        };
        assert_eq!(find_refresh_target(&targets, &by_display).unwrap().name, "sink");
    }

    #[test]
    fn refresh_target_rejects_unknown_or_ambiguous_peers() {
        let cfg = source_config("u-other");
        let targets = load_targets(&cfg).unwrap();
        let request = RefreshRequest {
            requester_uid: "u-sink".to_string(),
            requester_node_id: "sink-node".to_string(),
            hub_uid: "u-hub".to_string(),
        };
        let err = find_refresh_target(&targets, &request).unwrap_err().to_string();
        assert!(err.contains("未授权"), "{err}");
    }
}
