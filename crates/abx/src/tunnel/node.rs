#![allow(clippy::similar_names)]

//! node：监听直连请求，并主动连接 hub 维护控制连接（注册 / 中继回连 / 心跳）。

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use abx_core::config::{COOKIE_SINK_PORT, ChromeAccessMode, Config, CookieSyncMode};
use abx_core::{ErrorCode, NodeMessage};
use anyhow::{Context, Result, anyhow};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};

use super::{
    AuthLimiter, ChromePolicy, GrantStore, HANDSHAKE_TIMEOUT, HEARTBEAT_INTERVAL,
    HEARTBEAT_TIMEOUT, MAX_CONNECTIONS, RECONNECT_MAX, RECONNECT_MIN, TCP_CONNECT_TIMEOUT,
    authenticate_any, bridge_or_log, configure_tcp_keepalive, connect_local, current_access_policy,
    log, port_allowed, read_envelope, read_message, read_reply, send_error, send_error_code,
    send_error_grant_required, shutdown_signal, try_acquire_permit, validate_advertise,
    write_message, write_reply, write_request,
};

/// hub 以结构化 `invalid_token` 错误拒绝注册时返回的标记错误，避免靠错误文案子串判断。
#[derive(Debug)]
struct TokenRejected(String);

impl std::fmt::Display for TokenRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "hub 拒绝注册: {}", self.0)
    }
}

impl std::error::Error for TokenRejected {}

/// 串行化多个 hub 任务对 config.toml / cookie 配置与服务文件的并发刷新。
static CONFIG_AND_COOKIE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 在阻塞线程池中持久化某个 hub 的节点 token（写回对应 `[[node.hubs]]` 条目）。
async fn persist_hub_token_async(
    path: Option<PathBuf>,
    hub_ref: String,
    token: String,
) -> Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    tokio::task::spawn_blocking(move || {
        let _guard =
            CONFIG_AND_COOKIE_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::config::persist_hub_token(&path, &hub_ref, &token)
    })
    .await
    .map_err(|err| anyhow!("保存节点 token 任务失败: {err}"))?
}

/// 将从 hub 响应得到的稳定 uid/显示名写回配置（用于 hub 改名刷新与旧配置迁移）。
async fn persist_hub_info_async(
    path: Option<PathBuf>,
    hub_ref: String,
    hub_uid: String,
    hub_name: String,
) -> Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    tokio::task::spawn_blocking(move || {
        let _guard =
            CONFIG_AND_COOKIE_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = crate::config::persist_hub_info(&path, &hub_ref, &hub_uid, &hub_name)?;
        Ok(())
    })
    .await
    .map_err(|err| anyhow!("保存 hub 信息任务失败: {err}"))?
}

/// `abx node` 运行参数中的一个上游 hub。
#[derive(Debug, Clone)]
pub struct NodeHubRuntime {
    /// hub 稳定 uid（规范主键，用于写回 token/元数据、策略匹配与日志）。
    pub uid: String,
    /// hub 当前显示名快照。
    pub name: String,
    /// 旧配置兼容的派生密钥盐值（为空时使用 `uid`）。
    pub key_salt: String,
    /// hub 地址。
    pub address: SocketAddr,
    /// 当前已持有的网络 token（未审批时为空）。
    pub token: String,
}

struct NodeTarget {
    uid: String,
    name: String,
    address: SocketAddr,
    token: String,
    node_key: Option<String>,
}

struct NodeState {
    /// 每个已配置 hub 一个 token 槽位；直连 Connect 接受任意一个非空 token。
    tokens: Vec<Arc<RwLock<String>>>,
    /// 与 `tokens` 对齐的 hub 稳定 uid（可被握手响应刷新，用于匹配 peer.hub）。
    token_hubs: Vec<Arc<RwLock<String>>>,
    allowed_ports: Vec<u16>,
    auth: AuthLimiter,
    conn_limit: Arc<Semaphore>,
    policy: ChromePolicy,
    config_path: Option<PathBuf>,
    grants: GrantStore,
}

/// 探测本机回环端口是否正在监听（用于 `abw nodes` 的 Chrome 状态）。
async fn probe_local_port(port: u16) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_millis(300), TcpStream::connect(("127.0.0.1", port)),)
            .await,
        Ok(Ok(_))
    )
}

/// 运行普通 node 守护进程：监听直连请求，并同时连接配置中的所有 hub。
///
/// `allowed_ports` 是允许转发的本机 `127.0.0.1` 端口白名单。
/// `hubs` 为空时仍正常监听，便于先 `abx init --as node` 再通过 `abx node hub add` 增量配置。
///
/// # Errors
///
/// token / `node_id` 为空、`advertise` 非法、监听绑定失败或 cookie 转发端口绑定失败等返回错误。
#[expect(
    clippy::too_many_arguments,
    reason = "节点协议握手处理函数参数来自消息字段，拆分结构体反而增加调用噪音"
)]
pub async fn run_node(
    listen: SocketAddr,
    node_id: String,
    node_uid: String,
    node_key: String,
    advertise: Option<String>,
    hubs: Vec<NodeHubRuntime>,
    allowed_ports: Vec<u16>,
    config_path: Option<PathBuf>,
    cookie_home: Option<PathBuf>,
) -> Result<()> {
    if node_key.trim().is_empty() {
        return Err(anyhow!(
            "缺少节点身份密钥：请执行 `abx init`（默认 node 角色）自动生成 node_key"
        ));
    }
    if node_id.trim().is_empty() {
        return Err(anyhow!("node_id 不能为空（--id 或配置 [node].id）"));
    }
    super::enroll::validate_node_uid(&node_uid)?;
    if let Some(addr) = advertise.as_deref().filter(|s| !s.trim().is_empty()) {
        validate_advertise(addr)?;
    }
    let listener =
        TcpListener::bind(listen).await.with_context(|| format!("监听 {listen} 失败"))?;
    let local = listener.local_addr().context("获取监听地址失败")?;
    let scope = format!("node {node_id}");
    super::log_listener_start(&scope, local, &allowed_ports);
    if !local.ip().is_loopback() {
        log(&scope, "提示：监听非回环地址；协议为明文 TCP，请仅在可信局域网 / WireGuard 使用");
    }
    if hubs.is_empty() {
        log(&scope, "尚未配置 hub；可执行 `abx node hub add <host[:port]>` 添加，服务会继续监听");
    }
    let targets = hubs
        .into_iter()
        .map(|hub| {
            let salt = if hub.key_salt.trim().is_empty() {
                hub.uid.as_str()
            } else {
                hub.key_salt.as_str()
            };
            NodeTarget {
                node_key: Some(super::enroll::derive_hub_node_key(&node_key, salt)),
                uid: hub.uid,
                name: hub.name,
                address: hub.address,
                token: hub.token,
            }
        })
        .collect();
    let shutdown = shutdown_signal();
    serve_node_multi(
        listener,
        node_id,
        node_uid,
        advertise,
        targets,
        allowed_ports,
        config_path,
        cookie_home,
        shutdown,
    )
    .await
}

/// 运行 node 主循环（测试可注入 `shutdown`、hub 地址与白名单）。
#[cfg(test)]
pub(super) async fn serve_node<F>(
    listener: TcpListener,
    node_id: String,
    token: String,
    advertise: Option<String>,
    hub: SocketAddr,
    allowed_ports: Vec<u16>,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    serve_node_with_identity(
        listener,
        node_id,
        token,
        Some("test-node-key-0123456789abcdef0123456789".to_string()),
        advertise,
        hub,
        allowed_ports,
        None,
        None,
        shutdown,
    )
    .await
}

#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "节点协议握手处理函数参数来自消息字段，拆分结构体反而增加调用噪音"
)]
pub(super) async fn serve_node_with_identity<F>(
    listener: TcpListener,
    node_id: String,
    token: String,
    node_key: Option<String>,
    advertise: Option<String>,
    hub: SocketAddr,
    allowed_ports: Vec<u16>,
    config_path: Option<PathBuf>,
    cookie_home: Option<PathBuf>,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    let node_uid = node_key
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map_or_else(|| node_id.clone(), abx_core::config::node_uid_from_key);
    let target = NodeTarget {
        uid: "hub".to_string(),
        name: "hub".to_string(),
        address: hub,
        token,
        node_key: node_key.filter(|s| !s.trim().is_empty()),
    };
    serve_node_multi(
        listener,
        node_id,
        node_uid,
        advertise,
        vec![target],
        allowed_ports,
        config_path,
        cookie_home,
        shutdown,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "节点协议握手处理函数参数来自消息字段，拆分结构体反而增加调用噪音"
)]
async fn serve_node_multi<F>(
    listener: TcpListener,
    node_id: String,
    node_uid: String,
    advertise: Option<String>,
    targets: Vec<NodeTarget>,
    allowed_ports: Vec<u16>,
    config_path: Option<PathBuf>,
    cookie_home: Option<PathBuf>,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    let listen_port = listener.local_addr().context("获取监听地址失败")?.port();
    let token_slots: Vec<Arc<RwLock<String>>> =
        targets.iter().map(|target| Arc::new(RwLock::new(target.token.clone()))).collect();
    let token_hubs: Vec<Arc<RwLock<String>>> =
        targets.iter().map(|target| Arc::new(RwLock::new(target.uid.clone()))).collect();
    let initial_policy = current_access_policy(
        config_path.as_deref(),
        &ChromePolicy::default_allow(),
        &allowed_ports,
    )
    .policy;
    let state = Arc::new(NodeState {
        tokens: token_slots.clone(),
        token_hubs: token_hubs.clone(),
        allowed_ports: allowed_ports.clone(),
        auth: AuthLimiter::new(),
        conn_limit: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        policy: initial_policy.clone(),
        config_path: config_path.clone(),
        grants: GrantStore::default(),
    });
    let accept_state = Arc::clone(&state);
    let accept_task = tokio::spawn(async move {
        serve_node_listener(listener, accept_state).await;
    });
    // cookie sink 本地服务（仅本机回环，经节点网络隧道访问）
    let mut sink_task = None;
    if allowed_ports.contains(&COOKIE_SINK_PORT)
        && let Some(home) = cookie_home.clone()
    {
        let sink_listener = TcpListener::bind(("127.0.0.1", COOKIE_SINK_PORT))
            .await
            .with_context(|| format!("监听 cookie sink 端口 127.0.0.1:{COOKIE_SINK_PORT} 失败"))?;
        let fixed_tokens: Vec<String> = token_slots
            .iter()
            .filter_map(|slot| slot.read().ok().map(|v| v.clone()))
            .filter(|v| !v.trim().is_empty())
            .collect();
        sink_task = Some(tokio::spawn(crate::cookie_sync::serve_cookie_sink(
            sink_listener,
            home,
            config_path.clone(),
            fixed_tokens,
        )));
    }
    // cookie source 事件 watcher（按配置 cookie_sync=source 生效；每次循环实时读取配置）
    let source_refresh = match (cookie_home.clone(), config_path.clone()) {
        (Some(home), Some(path)) => Some(crate::cookie_watch::spawn_source_worker(home, path)),
        _ => None,
    };
    let relay_limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut hub_tasks = Vec::new();
    for (index, target) in targets.into_iter().enumerate() {
        let token_slot = Arc::clone(&token_slots[index]);
        let hub_key_slot = Arc::clone(&token_hubs[index]);
        let advertise = advertise.clone().filter(|s| !s.trim().is_empty());
        let allowed = allowed_ports.clone();
        let relay = Arc::clone(&relay_limit);
        let config_path = config_path.clone();
        let node_id = node_id.clone();
        let node_uid = node_uid.clone();
        let policy = initial_policy.clone();
        let grants = Arc::clone(&state);
        let source_refresh = source_refresh.clone();
        hub_tasks.push(tokio::spawn(async move {
            maintain_hub_connection(
                target.uid,
                target.name,
                target.address,
                node_id,
                node_uid,
                target.node_key,
                token_slot,
                hub_key_slot,
                listen_port,
                advertise,
                allowed,
                relay,
                config_path,
                policy,
                grants,
                source_refresh,
            )
            .await;
        }));
    }
    tokio::pin!(shutdown);
    shutdown.await;
    accept_task.abort();
    for task in hub_tasks {
        task.abort();
    }
    if let Some(task) = sink_task {
        task.abort();
    }
    Ok(())
}

async fn serve_node_listener(listener: TcpListener, state: Arc<NodeState>) {
    loop {
        match listener.accept().await {
            Ok((socket, peer)) => {
                configure_tcp_keepalive(&socket, "node");
                if state.auth.is_blocked(peer.ip()) {
                    log("node", &format!("拒绝 {peer}：鉴权失败次数过多，暂时封禁"));
                    continue;
                }
                let Some(permit) = try_acquire_permit(&state.conn_limit) else {
                    log("node", &format!("拒绝 {peer}：并发连接数已达上限"));
                    continue;
                };
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    let _permit = permit;
                    handle_node_connection(socket, peer, state).await;
                });
            }
            Err(err) => log("node", &format!("accept 失败: {err}")),
        }
    }
}

#[expect(clippy::too_many_lines, reason = "直连握手集中处理 token、身份、grant 与策略校验")]
async fn handle_node_connection(mut socket: TcpStream, peer: SocketAddr, state: Arc<NodeState>) {
    let first = match tokio::time::timeout(HANDSHAKE_TIMEOUT, read_envelope(&mut socket)).await {
        Ok(Ok(Some(envelope))) => envelope,
        Ok(Ok(None)) => return,
        Ok(Err(err)) => {
            log("node", &format!("{peer} 握手失败: {err:#}"));
            return;
        }
        Err(_) => {
            log("node", &format!("{peer} 握手超时"));
            return;
        }
    };
    let req_id = first.req_id;
    let req_id = req_id.as_deref();
    match first.message {
        NodeMessage::Connect { token, source_node, node_key, target_port, grant } => {
            let expected: Vec<String> = state
                .tokens
                .iter()
                .filter_map(|slot| slot.read().ok().map(|value| value.clone()))
                .filter(|value| !value.trim().is_empty())
                .collect();
            if !authenticate_any(&state.auth, &expected, peer.ip(), &token, req_id, &mut socket)
                .await
            {
                return;
            }
            if target_port == 0 {
                send_error(&mut socket, req_id, "target_port 无效").await;
                return;
            }
            let matched_hub = state
                .tokens
                .iter()
                .zip(state.token_hubs.iter())
                .find(|(slot, _)| {
                    slot.read().is_ok_and(|value| super::token_matches(&value, &token))
                })
                .map(|(_, hub)| hub.read().map(|v| v.clone()).unwrap_or_default());
            let access = current_access_policy(
                state.config_path.as_deref(),
                &state.policy,
                &state.allowed_ports,
            );
            let policy = &access.policy;
            let allowed_ports = &access.allowed_ports;
            if !port_allowed(allowed_ports, target_port) {
                send_error_code(
                    &mut socket,
                    req_id,
                    ErrorCode::Forbidden,
                    format!("目标端口 {target_port} 不在允许转发列表（[node].allowed_ports）"),
                )
                .await;
                return;
            }
            if policy.access == ChromeAccessMode::Allowlist && target_port != COOKIE_SINK_PORT {
                let Some(grant) = grant.as_deref().filter(|g| !g.trim().is_empty()) else {
                    send_error_grant_required(
                        &mut socket,
                        req_id,
                        "目标节点启用 chrome_access=allowlist，缺少 Chrome 访问 grant",
                    )
                    .await;
                    return;
                };
                let hub_name = matched_hub.as_deref();
                let pending = match state.grants.consume(
                    grant,
                    hub_name,
                    target_port,
                    &source_node,
                    &node_key,
                ) {
                    Ok(pending) => pending,
                    Err(message) => {
                        send_error_code(&mut socket, req_id, ErrorCode::Forbidden, message).await;
                        return;
                    }
                };
                if let Err(message) =
                    policy.decide(hub_name, &pending.source_node, target_port, allowed_ports)
                {
                    send_error_code(&mut socket, req_id, ErrorCode::Forbidden, message).await;
                    return;
                }
            }
            let mut target = match connect_local(target_port).await {
                Ok(stream) => stream,
                Err(err) => {
                    send_error(&mut socket, req_id, err.to_string()).await;
                    return;
                }
            };
            if write_reply(&mut socket, req_id, &NodeMessage::ConnectOk).await.is_err() {
                return;
            }
            bridge_or_log(&mut socket, &mut target, "node 直连").await;
        }
        _ => {
            let _ = send_error(&mut socket, req_id, "节点仅接受直连 Connect 握手").await;
        }
    }
}

/// 读取当前配置中的节点自述说明；旧配置缺省为空。
fn node_description(config_path: Option<&std::path::Path>) -> String {
    let Some(path) = config_path else {
        return String::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let Ok(config) = Config::parse(&text) else {
        return String::new();
    };
    config.node.description.trim().to_string()
}

/// 只有本机确实是 `cookie_sync=source` 且已启动 source worker 时，才向 hub
/// 声明 `cookie_refresh_v1`；sink-only 节点不应被 hub 误认为可补拉目标。
fn node_capabilities(
    config_path: Option<&std::path::Path>,
    source_worker_ready: bool,
) -> Vec<String> {
    if !source_worker_ready {
        return Vec::new();
    }
    let Some(path) = config_path else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(config) = Config::parse(&text) else {
        return Vec::new();
    };
    if config.node.cookie_sync != CookieSyncMode::Source {
        return Vec::new();
    }
    vec![abx_core::NODE_CAP_COOKIE_REFRESH.to_string()]
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn maintain_hub_connection(
    mut hub_uid: String,
    hub_name: String,
    hub_addr: SocketAddr,
    node_id: String,
    node_uid: String,
    node_key: Option<String>,
    token_state: Arc<RwLock<String>>,
    hub_key_slot: Arc<RwLock<String>>,
    listen_port: u16,
    advertise: Option<String>,
    allowed_ports: Vec<u16>,
    relay_limit: Arc<Semaphore>,
    config_path: Option<PathBuf>,
    policy: ChromePolicy,
    grants: Arc<NodeState>,
    source_refresh: Option<crate::cookie_watch::SourceWorkerHandle>,
) {
    let scope = format!("node {node_id} → hub {hub_name}");
    let mut backoff = RECONNECT_MIN;
    loop {
        let started = Instant::now();
        let capabilities = node_capabilities(config_path.as_deref(), source_refresh.is_some());
        let description = node_description(config_path.as_deref());
        let current = token_state.read().map(|v| v.clone()).unwrap_or_default();
        let outcome = if current.trim().is_empty() {
            match enroll_with_hub(
                hub_addr,
                &node_uid,
                &node_id,
                &description,
                node_key.as_deref().unwrap_or_default(),
                listen_port,
                advertise.clone(),
            )
            .await
            {
                Ok(welcome) => {
                    let token = welcome.token;
                    if !welcome.hub_uid.trim().is_empty() && welcome.hub_uid != hub_uid {
                        hub_uid.clone_from(&welcome.hub_uid);
                        if let Ok(mut slot) = hub_key_slot.write() {
                            (*slot).clone_from(&hub_uid);
                        }
                    }
                    if let Err(err) =
                        persist_hub_token_async(config_path.clone(), hub_uid.clone(), token.clone())
                            .await
                    {
                        log(&scope, &format!("保存节点 token 失败，本轮不继续上线: {err:#}"));
                        Err(err)
                    } else {
                        if !welcome.hub_id.trim().is_empty()
                            && !welcome.hub_uid.trim().is_empty()
                            && let Err(err) = persist_hub_info_async(
                                config_path.clone(),
                                hub_uid.clone(),
                                welcome.hub_uid.clone(),
                                welcome.hub_id.clone(),
                            )
                            .await
                        {
                            log(&scope, &format!("刷新 hub 元数据失败: {err:#}"));
                        }
                        if let Ok(mut guard) = token_state.write() {
                            (*guard).clone_from(&token);
                        }
                        log(&scope, "hub 已批准加入，已获取节点网络 token");
                        hub_session(
                            hub_addr,
                            &hub_uid,
                            Arc::clone(&hub_key_slot),
                            &hub_name,
                            &node_id,
                            &node_uid,
                            &description,
                            node_key.as_deref().unwrap_or_default(),
                            &token,
                            listen_port,
                            advertise.clone(),
                            allowed_ports.clone(),
                            Arc::clone(&relay_limit),
                            config_path.clone(),
                            policy.clone(),
                            Arc::clone(&grants),
                            source_refresh.clone(),
                            capabilities.clone(),
                        )
                        .await
                    }
                }
                Err(err) => Err(err),
            }
        } else {
            hub_session(
                hub_addr,
                &hub_uid,
                Arc::clone(&hub_key_slot),
                &hub_name,
                &node_id,
                &node_uid,
                &description,
                node_key.as_deref().unwrap_or_default(),
                &current,
                listen_port,
                advertise.clone(),
                allowed_ports.clone(),
                Arc::clone(&relay_limit),
                config_path.clone(),
                policy.clone(),
                Arc::clone(&grants),
                source_refresh.clone(),
                capabilities.clone(),
            )
            .await
        };
        let mut retry_now = false;
        match outcome {
            Ok(()) => log(&scope, "hub 控制连接已结束，准备重连"),
            Err(err) => {
                log(&scope, &format!("hub 连接失败: {err:#}"));
                // 网络 token 被轮换（例如 hub 吊销了其他节点）时，已批准节点用 node_key 自动重新获取。
                if node_key.is_some() && err.downcast_ref::<TokenRejected>().is_some() {
                    if let Err(persist_err) =
                        persist_hub_token_async(config_path.clone(), hub_uid.clone(), String::new())
                            .await
                    {
                        log(&scope, &format!("清空旧节点 token 失败: {persist_err:#}"));
                    }
                    if let Ok(mut guard) = token_state.write() {
                        guard.clear();
                    }
                    log(&scope, "网络 token 已失效，准备用 node_key 自动重新申请");
                    backoff = RECONNECT_MIN;
                    retry_now = true;
                }
            }
        }
        if retry_now {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        if started.elapsed() >= Duration::from_secs(10) {
            backoff = RECONNECT_MIN;
        }
        let jitter_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::from(d.subsec_millis() % 500));
        tokio::time::sleep(backoff + Duration::from_millis(jitter_ms)).await;
        backoff = (backoff * 2).min(RECONNECT_MAX);
    }
}

struct HubWelcome {
    token: String,
    hub_id: String,
    hub_uid: String,
}

async fn enroll_with_hub(
    hub_addr: SocketAddr,
    node_uid: &str,
    node_id: &str,
    description: &str,
    node_key: &str,
    listen_port: u16,
    advertise: Option<String>,
) -> Result<HubWelcome> {
    let mut socket = tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(hub_addr))
        .await
        .context("连接 hub 超时")?
        .with_context(|| format!("连接 hub {hub_addr} 失败"))?;
    configure_tcp_keepalive(&socket, "node->hub");
    let req_id = write_request(
        &mut socket,
        &NodeMessage::Enroll {
            node_uid: node_uid.to_string(),
            node_id: node_id.to_string(),
            description: description.to_string(),
            node_key: node_key.to_string(),
            listen_port,
            advertise,
        },
    )
    .await?;
    let response = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_reply(&mut socket, &req_id))
        .await
        .context("等待 hub 审批结果超时")?
        .context("读取 hub 审批结果失败")?;
    match response {
        Some(NodeMessage::EnrollOk { token, hub_id, hub_uid, .. }) if !token.trim().is_empty() => {
            Ok(HubWelcome { token, hub_id, hub_uid })
        }
        Some(NodeMessage::EnrollPending { .. }) => Err(anyhow!(
            "节点 `{node_id}` 等待 hub 管理员批准（在 hub 机器执行 `abx hub approve {node_id}`）"
        )),
        Some(NodeMessage::EnrollRejected { message }) => {
            Err(anyhow!("hub 拒绝节点加入: {message}"))
        }
        Some(NodeMessage::Error { message, .. }) => Err(anyhow!("hub 拒绝节点加入: {message}")),
        Some(other) => Err(anyhow!("hub 返回了意外消息: {other:?}")),
        None => Err(anyhow!("hub 在审批后关闭了连接")),
    }
}

#[allow(clippy::too_many_arguments)]
#[expect(clippy::too_many_lines, reason = "节点控制会话集中处理注册、心跳、授权请求与 grant 缓存")]
async fn hub_session(
    hub_addr: SocketAddr,
    hub_uid: &str,
    hub_key_slot: Arc<RwLock<String>>,
    _hub_name: &str,
    node_id: &str,
    node_uid: &str,
    description: &str,
    node_key: &str,
    token: &str,
    listen_port: u16,
    advertise: Option<String>,
    allowed_ports: Vec<u16>,
    relay_limit: Arc<Semaphore>,
    config_path: Option<PathBuf>,
    policy: ChromePolicy,
    grants: Arc<NodeState>,
    source_refresh: Option<crate::cookie_watch::SourceWorkerHandle>,
    capabilities: Vec<String>,
) -> Result<()> {
    let mut socket = tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(hub_addr))
        .await
        .context("连接 hub 超时")?
        .with_context(|| format!("连接 hub {hub_addr} 失败"))?;
    configure_tcp_keepalive(&socket, "node->hub");
    let req_id = write_request(
        &mut socket,
        &NodeMessage::Register {
            token: token.to_string(),
            node_uid: node_uid.to_string(),
            node_id: node_id.to_string(),
            description: description.to_string(),
            node_key: node_key.to_string(),
            listen_port,
            advertise,
            capabilities: capabilities.clone(),
        },
    )
    .await?;
    let response = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_reply(&mut socket, &req_id))
        .await
        .context("等待 hub RegisterOk 超时")?
        .context("读取 hub RegisterOk 失败")?;
    let mut effective_hub_uid = hub_uid.to_string();
    match response {
        Some(NodeMessage::RegisterOk { hub_id, hub_uid: reported_uid, .. }) => {
            if !reported_uid.trim().is_empty() && reported_uid != effective_hub_uid {
                effective_hub_uid.clone_from(&reported_uid);
                if let Ok(mut slot) = hub_key_slot.write() {
                    (*slot).clone_from(&effective_hub_uid);
                }
            }
            if !hub_id.trim().is_empty() && !reported_uid.trim().is_empty() {
                let _ = persist_hub_info_async(
                    config_path.clone(),
                    hub_uid.to_string(),
                    reported_uid,
                    hub_id,
                )
                .await;
            }
        }
        Some(NodeMessage::Error { code: Some(ErrorCode::InvalidToken), message, .. }) => {
            return Err(anyhow::Error::new(TokenRejected(message)));
        }
        Some(NodeMessage::Error { message, .. }) => return Err(anyhow!("hub 拒绝注册: {message}")),
        Some(other) => return Err(anyhow!("hub 返回了意外消息: {other:?}")),
        None => return Err(anyhow!("hub 在注册后关闭了连接")),
    }
    let (mut reader, mut writer) = socket.into_split();
    let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<NodeMessage>();
    let mut last_seen = Instant::now();
    let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;
    loop {
        tokio::select! {
            incoming = read_message(&mut reader) => {
                let msg = incoming?;
                last_seen = Instant::now();
                match msg {
                    Some(NodeMessage::RelayRequest {
                        stream_id,
                        source_node,
                        node_key,
                        target_port,
                        grant,
                    }) => {
                        let access =
                            current_access_policy(config_path.as_deref(), &policy, &allowed_ports);
                        let policy = &access.policy;
                        let mut denied: Option<(String, bool)> = None;
                        if target_port == 0 {
                            denied = Some(("target_port 无效".to_string(), false));
                        } else if !port_allowed(&access.allowed_ports, target_port) {
                            denied = Some((
                                format!(
                                    "目标端口 {target_port} 不在允许转发列表（[node].allowed_ports）"
                                ),
                                false,
                            ));
                        } else if policy.access == ChromeAccessMode::Allowlist
                            && target_port != COOKIE_SINK_PORT
                        {
                            match grant.filter(|g| !g.trim().is_empty()) {
                                Some(value) => {
                                    match grants.grants.consume(
                                        &value,
                                        Some(effective_hub_uid.as_str()),
                                        target_port,
                                        &source_node,
                                        &node_key,
                                    ) {
                                        Ok(pending) => {
                                            if let Err(message) = policy.decide(
                                                Some(effective_hub_uid.as_str()),
                                                &pending.source_node,
                                                target_port,
                                                &access.allowed_ports,
                                            ) {
                                                denied = Some((message, false));
                                            }
                                        }
                                        Err(message) => denied = Some((message, false)),
                                    }
                                }
                                None => {
                                    denied = Some((
                                        "目标节点启用 chrome_access=allowlist，缺少 Chrome 访问 grant"
                                            .to_string(),
                                        true,
                                    ));
                                }
                            }
                        }
                        if let Some((message, grant_required)) = denied {
                            send_relay_failed(&outbound_tx, &stream_id, message, grant_required);
                        } else if let Some(permit) = try_acquire_permit(&relay_limit) {
                            let tx = outbound_tx.clone();
                            let token = token.to_string();
                            let node_id = node_uid.to_string();
                            let allowed = access.allowed_ports.clone();
                            tokio::spawn(async move {
                                let _permit = permit;
                                handle_relay_request(
                                    hub_addr,
                                    &token,
                                    &node_id,
                                    &stream_id,
                                    target_port,
                                    &allowed,
                                    tx,
                                )
                                .await;
                            });
                        } else {
                            send_relay_failed(
                                &outbound_tx,
                                &stream_id,
                                "节点中继并发数已达上限".to_string(),
                                false,
                            );
                        }
                    }
                    Some(NodeMessage::AccessRequest {
                        request_id,
                        source_node,
                        source_key_hash,
                        target_port,
                    }) => {
                        let access =
                            current_access_policy(config_path.as_deref(), &policy, &allowed_ports);
                        let decision = access.policy.decide(
                            Some(effective_hub_uid.as_str()),
                            &source_node,
                            target_port,
                            &access.allowed_ports,
                        );
                        let reply = match decision {
                            Ok(()) => match grants.grants.issue(
                                Some(effective_hub_uid.clone()),
                                &source_node,
                                &source_key_hash,
                                target_port,
                            ) {
                                Ok((grant, expires_in_secs)) => NodeMessage::AccessDecision {
                                    request_id,
                                    allowed: true,
                                    grant: Some(grant),
                                    expires_in_secs,
                                    message: None,
                                },
                                Err(message) => NodeMessage::AccessDecision {
                                    request_id,
                                    allowed: false,
                                    grant: None,
                                    expires_in_secs: 0,
                                    message: Some(message),
                                },
                            },
                            Err(message) => NodeMessage::AccessDecision {
                                request_id,
                                allowed: false,
                                grant: None,
                                expires_in_secs: 0,
                                message: Some(message),
                            },
                        };
                        let _ = outbound_tx.send(reply);
                    }
                    Some(NodeMessage::AccessProbe { request_id, source_node }) => {
                        let access =
                            current_access_policy(config_path.as_deref(), &policy, &allowed_ports);
                        let chrome_port = access.policy.chrome_port;
                        let decision = access.policy.decide(
                            Some(effective_hub_uid.as_str()),
                            &source_node,
                            chrome_port,
                            &access.allowed_ports,
                        );
                        let (allowed, chrome_listening, chrome_ws_path, message) = match decision {
                            Ok(()) => {
                                let listening = probe_local_port(chrome_port).await;
                                let ws_path = if listening {
                                    crate::chrome_debug::devtools_ws_path(chrome_port)
                                } else {
                                    None
                                };
                                (true, listening, ws_path, None)
                            }
                            Err(message) => (false, false, None, Some(message)),
                        };
                        let _ = outbound_tx.send(NodeMessage::AccessProbeResult {
                            request_id,
                            allowed,
                            chrome_port,
                            chrome_listening,
                            chrome_ws_path,
                            message,
                        });
                    }
                    Some(NodeMessage::CookieRefreshRequest {
                        request_id,
                        requester_uid,
                        requester_node_id,
                        hub_uid,
                    }) => {
                        let tx = outbound_tx.clone();
                        match source_refresh.clone() {
                            Some(handle) => {
                                tokio::spawn(async move {
                                    let outcome = handle
                                        .request_refresh(crate::cookie_watch::RefreshRequest {
                                            requester_uid,
                                            requester_node_id,
                                            hub_uid,
                                        })
                                        .await;
                                    let msg = match outcome {
                                        Ok(outcome) => NodeMessage::CookieRefreshOk {
                                            request_id,
                                            cookies: outcome.cookies,
                                            generated_at: outcome.generated_at,
                                        },
                                        Err(err) => NodeMessage::CookieRefreshFailed {
                                            request_id,
                                            message: format!("{err:#}"),
                                        },
                                    };
                                    let _ = tx.send(msg);
                                });
                            }
                            None => {
                                let _ = outbound_tx.send(NodeMessage::CookieRefreshFailed {
                                    request_id,
                                    message: "本节点未运行 cookie source worker".to_string(),
                                });
                            }
                        }
                    }
                    Some(NodeMessage::Ping) => {
                        let _ = outbound_tx.send(NodeMessage::Pong);
                    }
                    Some(_) => {}
                    None => return Ok(()),
                }
            }
            outbound = outbound_rx.recv() => {
                let Some(msg) = outbound else { return Ok(()); };
                write_message(&mut writer, &msg).await?;
            }
            _ = ticker.tick() => {
                if last_seen.elapsed() > HEARTBEAT_TIMEOUT {
                    return Err(anyhow!("hub 控制连接心跳超时"));
                }
                let _ = outbound_tx.send(NodeMessage::Ping);
            }
        }
    }
}

fn send_relay_failed(
    tx: &mpsc::UnboundedSender<NodeMessage>,
    stream_id: &str,
    message: String,
    grant_required: bool,
) {
    let _ = tx.send(NodeMessage::RelayFailed {
        stream_id: stream_id.to_string(),
        grant_required: grant_required.then_some(true),
        message,
    });
}

async fn handle_relay_request(
    hub_addr: SocketAddr,
    token: &str,
    node_id: &str,
    stream_id: &str,
    target_port: u16,
    allowed_ports: &[u16],
    control_tx: mpsc::UnboundedSender<NodeMessage>,
) {
    if target_port == 0 {
        send_relay_failed(&control_tx, stream_id, "target_port 无效".to_string(), false);
        return;
    }
    if !port_allowed(allowed_ports, target_port) {
        send_relay_failed(
            &control_tx,
            stream_id,
            format!("目标端口 {target_port} 不在允许转发列表（[node].allowed_ports）"),
            false,
        );
        return;
    }
    let mut target = match connect_local(target_port).await {
        Ok(stream) => stream,
        Err(err) => {
            send_relay_failed(&control_tx, stream_id, err.to_string(), false);
            return;
        }
    };
    let mut hub =
        match tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(hub_addr)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(err)) => {
                send_relay_failed(
                    &control_tx,
                    stream_id,
                    format!("连接 hub {hub_addr} 失败: {err}"),
                    false,
                );
                return;
            }
            Err(_) => {
                send_relay_failed(&control_tx, stream_id, "连接 hub 超时".to_string(), false);
                return;
            }
        };
    configure_tcp_keepalive(&hub, "node relay");
    let req_id = match write_request(
        &mut hub,
        &NodeMessage::RelayJoin {
            token: token.to_string(),
            stream_id: stream_id.to_string(),
            node_id: node_id.to_string(),
        },
    )
    .await
    {
        Ok(req_id) => req_id,
        Err(err) => {
            send_relay_failed(&control_tx, stream_id, format!("发送 RelayJoin 失败: {err}"), false);
            return;
        }
    };
    let response = match tokio::time::timeout(HANDSHAKE_TIMEOUT, read_reply(&mut hub, &req_id))
        .await
    {
        Ok(Ok(Some(msg))) => msg,
        Ok(Ok(None)) => {
            send_relay_failed(
                &control_tx,
                stream_id,
                "hub 在加入中继后关闭了连接".to_string(),
                false,
            );
            return;
        }
        Ok(Err(err)) => {
            send_relay_failed(
                &control_tx,
                stream_id,
                format!("读取 RelayJoinOk 失败: {err:#}"),
                false,
            );
            return;
        }
        Err(_) => {
            send_relay_failed(&control_tx, stream_id, "等待 RelayJoinOk 超时".to_string(), false);
            return;
        }
    };
    match response {
        NodeMessage::RelayJoinOk { .. } => {}
        NodeMessage::Error { message, .. } => {
            send_relay_failed(&control_tx, stream_id, format!("hub 拒绝中继: {message}"), false);
            return;
        }
        other => {
            send_relay_failed(
                &control_tx,
                stream_id,
                format!("hub 返回了意外消息: {other:?}"),
                false,
            );
            return;
        }
    }
    bridge_or_log(&mut hub, &mut target, &format!("node {node_id} 中继")).await;
}

#[cfg(test)]
mod capability_tests {
    use super::*;

    #[test]
    fn cookie_refresh_capability_requires_source_role_and_worker() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[node]\nid = \"source\"\ncookie_sync = \"source\"\n").unwrap();
        assert_eq!(
            node_capabilities(Some(&path), true),
            vec![abx_core::NODE_CAP_COOKIE_REFRESH.to_string()]
        );
        assert_eq!(node_capabilities(Some(&path), false), Vec::<String>::new());
        std::fs::write(&path, "[node]\nid = \"sink\"\ncookie_sync = \"sink\"\n").unwrap();
        assert_eq!(node_capabilities(Some(&path), true), Vec::<String>::new());
        assert_eq!(node_capabilities(None, true), Vec::<String>::new());
    }
}
