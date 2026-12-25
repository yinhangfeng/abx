#![allow(clippy::similar_names)]

//! hub：接受节点注册、维护在线表、提供 lookup 与中继兜底。

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use abx_core::config::{COOKIE_SINK_PORT, ChromeAccessMode};
use abx_core::{ChromeNodeInfo, ErrorCode, NodeMessage};
use anyhow::{Context, Result, anyhow};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Semaphore, mpsc, oneshot, watch};

use super::enroll::{self, EnrollmentDecision};
use super::{
    AuthLimiter, ChromePolicy, GrantStore, HANDSHAKE_TIMEOUT, HEARTBEAT_INTERVAL,
    HEARTBEAT_TIMEOUT, MAX_CONNECTIONS, RELAY_JOIN_TIMEOUT, authenticate, bridge_or_log,
    configure_tcp_keepalive, connect_local, current_access_policy, log, port_allowed,
    random_stream_id, read_envelope, read_message, send_error, send_error_code,
    send_error_grant_required, shutdown_signal, token_matches, try_acquire_permit,
    validate_advertise, write_message, write_reply,
};

struct NodeEntry {
    direct_addr: Option<String>,
    tx: mpsc::UnboundedSender<NodeMessage>,
    conn_id: u64,
    capabilities: Vec<String>,
}

struct PendingRelay {
    target_node: String,
    tx: oneshot::Sender<Result<TcpStream, RelayFailure>>,
    expires_at: Instant,
}

struct RelayFailure {
    message: String,
    grant_required: bool,
}

impl RelayFailure {
    fn plain(message: impl Into<String>) -> Self {
        Self { message: message.into(), grant_required: false }
    }
}

struct PendingQuery {
    target_node: String,
    tx: oneshot::Sender<Result<NodeMessage, String>>,
    expires_at: Instant,
}

struct PendingCookieRefresh {
    target_node: String,
    tx: oneshot::Sender<Result<(usize, i64), String>>,
    expires_at: Instant,
}

/// 未鉴权 `Enroll` 请求限速：每 IP 60 秒窗口最多 30 次，超限封禁 60 秒。
const ENROLL_MAX_INVALID: u32 = 30;
const ENROLL_MAX_REQUESTS: u32 = 240;
const ENROLL_WINDOW: Duration = Duration::from_secs(60);
const ENROLL_BLOCK: Duration = Duration::from_secs(60);

struct HubState {
    hub_id: String,
    hub_uid: String,
    token: String,
    /// hub 自身作为客户端时的派生身份密钥摘要（校验 loopback `source_node = hub uid`）。
    hub_key_hash: String,
    self_direct: Option<String>,
    allowed_ports: Vec<u16>,
    nodes: Mutex<HashMap<String, NodeEntry>>,
    pending_relays: Mutex<HashMap<String, PendingRelay>>,
    pending_queries: Mutex<HashMap<String, PendingQuery>>,
    pending_cookie_refreshes: Mutex<HashMap<String, PendingCookieRefresh>>,
    /// 补拉控制帧的 nonce 去重窗口，防止同一帧在时效内被重放。
    recent_refresh_nonces: Mutex<HashMap<String, Instant>>,
    /// hub 自身作为 source 时，同一时间只处理一个补拉，避免重复导出。
    hub_refresh_inflight: Mutex<bool>,
    source_refresh: Option<crate::cookie_watch::SourceWorkerHandle>,
    auth: AuthLimiter,
    /// 统计格式非法的 Enroll 申请（严格限速）。
    enroll_limiter: AuthLimiter,
    /// 统所有 Enroll 请求（宽松上限，防止合法格式请求刷爆注册表）。
    enroll_request_limiter: AuthLimiter,
    conn_limit: Arc<Semaphore>,
    shutdown_tx: watch::Sender<bool>,
    next_conn: AtomicU64,
    nodes_path: PathBuf,
    token_path: Option<PathBuf>,
    policy: ChromePolicy,
    grants: GrantStore,
}

impl HubState {
    #[expect(
        clippy::too_many_arguments,
        reason = "hub 运行时状态字段集中初始化，拆分 builder 反而增加噪音"
    )]
    fn new(
        hub_id: String,
        hub_uid: String,
        token: String,
        hub_key_hash: String,
        self_direct: Option<String>,
        allowed_ports: Vec<u16>,
        nodes_path: PathBuf,
        token_path: Option<PathBuf>,
        policy: ChromePolicy,
        source_refresh: Option<crate::cookie_watch::SourceWorkerHandle>,
    ) -> Self {
        Self {
            hub_id,
            hub_uid,
            token,
            hub_key_hash,
            self_direct,
            allowed_ports,
            nodes: Mutex::new(HashMap::new()),
            pending_relays: Mutex::new(HashMap::new()),
            pending_queries: Mutex::new(HashMap::new()),
            pending_cookie_refreshes: Mutex::new(HashMap::new()),
            recent_refresh_nonces: Mutex::new(HashMap::new()),
            hub_refresh_inflight: Mutex::new(false),
            source_refresh,
            auth: AuthLimiter::new(),
            enroll_limiter: AuthLimiter::with_limits(
                ENROLL_MAX_INVALID,
                ENROLL_WINDOW,
                ENROLL_BLOCK,
            ),
            enroll_request_limiter: AuthLimiter::with_limits(
                ENROLL_MAX_REQUESTS,
                ENROLL_WINDOW,
                ENROLL_BLOCK,
            ),
            conn_limit: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            shutdown_tx: watch::channel(false).0,
            next_conn: AtomicU64::new(1),
            nodes_path,
            token_path,
            policy,
            grants: GrantStore::default(),
        }
    }

    async fn prune_expired_queries(&self) {
        let now = Instant::now();
        self.pending_queries.lock().await.retain(|_, entry| entry.expires_at > now);
        self.pending_cookie_refreshes.lock().await.retain(|_, entry| entry.expires_at > now);
    }

    /// 清理已经超过等待期限的挂起中继（正常情况下由等待任务自身清理，作为兜底）。
    async fn prune_expired_relays(&self) {
        let now = Instant::now();
        self.pending_relays.lock().await.retain(|_, entry| entry.expires_at > now);
    }

    /// 读取当前有效的共享网络 token；若提供配置文件路径且其中有非空 token，优先使用文件最新值
    /// （支持 `abx hub revoke` 轮换 token 后运行中的 hub 立即生效）。
    fn current_token(&self) -> String {
        if let Some(path) = self.token_path.as_deref()
            && let Ok(text) = std::fs::read_to_string(path)
            && let Ok(config) = abx_core::config::Config::parse(&text)
        {
            let token = config.node.network_token.trim();
            if !token.is_empty() {
                return token.to_string();
            }
        }
        self.token.clone()
    }

    /// 读取配置文件中最新的 hub 自述说明；无配置或旧配置缺省时为空。
    fn hub_description(&self) -> String {
        if let Some(path) = self.token_path.as_deref()
            && let Ok(text) = std::fs::read_to_string(path)
            && let Ok(config) = abx_core::config::Config::parse(&text)
        {
            return config.node.description.trim().to_string();
        }
        String::new()
    }
}

/// 运行 hub（hub 同时也是一个 node；`self_advertise` 用于其他节点直连 hub）。
///
/// `allowed_ports` 是 hub 自身作为目标节点时允许转发的本地端口白名单。
///
/// # Errors
///
/// token 为空、`self_advertise` 非法或监听地址绑定失败时返回错误。
#[expect(
    clippy::too_many_arguments,
    reason = "节点协议握手处理函数参数来自消息字段，拆分结构体反而增加调用噪音"
)]
pub async fn run_hub(
    listen: SocketAddr,
    hub_id: String,
    hub_uid: String,
    token: String,
    hub_key_hash: String,
    self_advertise: Option<String>,
    allowed_ports: Vec<u16>,
    nodes_path: PathBuf,
    token_path: Option<PathBuf>,
    cookie_home: Option<PathBuf>,
) -> Result<()> {
    if token.trim().is_empty() {
        return Err(anyhow!("节点网络尚未初始化 token，请先执行 `abx init --as hub`"));
    }
    if hub_key_hash.trim().is_empty() {
        return Err(anyhow!("hub 身份密钥摘要不能为空，请重新启动新版 `abx hub` 完成配置迁移"));
    }
    if let Some(addr) = self_advertise.as_deref().filter(|s| !s.trim().is_empty()) {
        validate_advertise(addr)?;
    }
    let listener =
        TcpListener::bind(listen).await.with_context(|| format!("监听 {listen} 失败"))?;
    let local = listener.local_addr().context("获取监听地址失败")?;
    let scope = format!("hub {hub_id}");
    super::log_listener_start(&scope, local, &allowed_ports);
    if !local.ip().is_loopback() {
        log(&scope, "提示：监听非回环地址；协议为明文 TCP，请仅在可信局域网 / WireGuard 使用");
    }
    serve_hub_inner(
        listener,
        hub_id,
        hub_uid,
        token,
        hub_key_hash,
        self_advertise,
        allowed_ports,
        nodes_path,
        token_path,
        cookie_home,
        shutdown_signal(),
    )
    .await
}

/// 带节点审批注册表的 hub 主循环（集成测试使用）。
#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "节点协议握手处理函数参数来自消息字段，拆分结构体反而增加调用噪音"
)]
pub(super) async fn serve_hub_with_registry<F>(
    listener: TcpListener,
    hub_id: String,
    token: String,
    hub_key_hash: String,
    self_direct: Option<String>,
    allowed_ports: Vec<u16>,
    nodes_path: PathBuf,
    token_path: Option<PathBuf>,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    let hub_uid = hub_id.clone();
    serve_hub_inner(
        listener,
        hub_id,
        hub_uid,
        token,
        hub_key_hash,
        self_direct,
        allowed_ports,
        nodes_path,
        token_path,
        None,
        shutdown,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "节点协议握手处理函数参数来自消息字段，拆分结构体反而增加调用噪音"
)]
async fn serve_hub_inner<F>(
    listener: TcpListener,
    hub_id: String,
    hub_uid: String,
    token: String,
    hub_key_hash: String,
    self_direct: Option<String>,
    allowed_ports: Vec<u16>,
    nodes_path: PathBuf,
    token_path: Option<PathBuf>,
    cookie_home: Option<PathBuf>,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    let sink_config_path = token_path.clone();
    let sink_enabled = allowed_ports.contains(&COOKIE_SINK_PORT);
    let initial_policy = current_access_policy(
        token_path.as_deref(),
        &ChromePolicy::default_allow(),
        &allowed_ports,
    )
    .policy;
    // cookie source 事件 watcher（按配置 cookie_sync=source 生效；每次循环实时读取配置）。
    // hub 是一等节点：与 `abx node` 一致地支持本机 Chrome 作为 cookie source。
    let source_refresh = match (cookie_home.clone(), token_path.clone()) {
        (Some(home), Some(path)) => Some(crate::cookie_watch::spawn_source_worker(home, path)),
        _ => None,
    };
    let state = Arc::new(HubState::new(
        hub_id,
        hub_uid,
        token,
        hub_key_hash,
        self_direct,
        allowed_ports,
        nodes_path,
        token_path.clone(),
        initial_policy,
        source_refresh,
    ));
    let mut sink_task = None;
    if sink_enabled && let Some(home) = cookie_home.clone() {
        let sink_listener = TcpListener::bind(("127.0.0.1", COOKIE_SINK_PORT))
            .await
            .with_context(|| format!("监听 cookie sink 端口 127.0.0.1:{COOKIE_SINK_PORT} 失败"))?;
        let current = state.current_token();
        sink_task = Some(tokio::spawn(crate::cookie_sync::serve_cookie_sink(
            sink_listener,
            home,
            sink_config_path,
            vec![current],
        )));
    }
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => {
                log("hub", "收到退出信号，停止监听");
                break;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((socket, peer)) => {
                        configure_tcp_keepalive(&socket, "hub");
                        if state.auth.is_blocked(peer.ip()) {
                            log("hub", &format!("拒绝 {peer}：鉴权失败次数过多，暂时封禁"));
                            continue;
                        }
                        let Some(permit) = try_acquire_permit(&state.conn_limit) else {
                            log("hub", &format!("拒绝 {peer}：并发连接数已达上限"));
                            continue;
                        };
                        let state = Arc::clone(&state);
                        tokio::spawn(async move {
                            let _permit = permit;
                            handle_hub_connection(state, socket, peer).await;
                        });
                    }
                    Err(err) => log("hub", &format!("accept 失败: {err}")),
                }
            }
        }
    }
    if let Some(task) = sink_task {
        task.abort();
    }
    // 通知已注册节点断开控制连接，触发客户端重连（进程正常退出/测试优雅关闭时）。
    let _ = state.shutdown_tx.send(true);
    Ok(())
}

#[expect(clippy::too_many_lines, reason = "hub 控制连接分发集中处理注册/心跳/授权/中继等协议消息")]
async fn handle_hub_connection(state: Arc<HubState>, mut socket: TcpStream, peer: SocketAddr) {
    let first = match tokio::time::timeout(HANDSHAKE_TIMEOUT, read_envelope(&mut socket)).await {
        Ok(Ok(Some(envelope))) => envelope,
        Ok(Ok(None)) => return,
        Ok(Err(err)) => {
            log("hub", &format!("{peer} 握手失败: {err:#}"));
            return;
        }
        Err(_) => {
            log("hub", &format!("{peer} 握手超时"));
            return;
        }
    };
    let req_id = first.req_id;
    let req_id = req_id.as_deref();
    let current_token = state.current_token();
    match first.message {
        NodeMessage::HubInfo => {
            let msg = NodeMessage::HubInfoOk {
                node_id: state.hub_id.clone(),
                node_uid: state.hub_uid.clone(),
                // 该能力表示 hub 支持补拉控制面路由，不表示 hub 自身是 cookie source。
                capabilities: vec![abx_core::NODE_CAP_COOKIE_REFRESH.to_string()],
            };
            let _ = write_reply(&mut socket, req_id, &msg).await;
        }
        NodeMessage::Enroll {
            node_uid,
            node_id,
            description,
            node_key,
            listen_port,
            advertise,
        } => {
            let node_uid = if node_uid.trim().is_empty() { node_id.clone() } else { node_uid };
            handle_enroll(
                &state,
                socket,
                peer,
                req_id,
                node_uid,
                node_id,
                description,
                node_key,
                listen_port,
                advertise,
            )
            .await;
        }
        NodeMessage::Register {
            token,
            node_uid,
            node_id,
            description,
            node_key,
            listen_port,
            advertise,
            capabilities,
        } => {
            if !authenticate(&state.auth, &current_token, peer.ip(), &token, req_id, &mut socket)
                .await
            {
                return;
            }
            let node_uid = if node_uid.trim().is_empty() { node_id.clone() } else { node_uid };
            if let Err(err) = enroll::validate_node_uid(&node_uid) {
                send_error(&mut socket, req_id, err.to_string()).await;
                return;
            }
            if let Err(err) = enroll::validate_node_id(&node_id) {
                send_error(&mut socket, req_id, err.to_string()).await;
                return;
            }
            if let Err(err) = validate_member_display_name(&state, &node_id) {
                send_error_code(&mut socket, req_id, ErrorCode::InvalidIdentity, err).await;
                return;
            }
            if let Err(err) = enroll::validate_node_key(&node_key) {
                send_error_code(&mut socket, req_id, ErrorCode::InvalidIdentity, err.to_string())
                    .await;
                return;
            }
            if listen_port == 0 {
                send_error(&mut socket, req_id, "listen_port 无效").await;
                return;
            }
            if let Err(reason) = enroll::register_node(
                &state.nodes_path,
                &node_uid,
                &node_id,
                &node_key,
                &description,
            ) {
                let _ = send_error_code(
                    &mut socket,
                    req_id,
                    ErrorCode::InvalidIdentity,
                    reason.to_string(),
                )
                .await;
                return;
            }
            if let Some(addr) = advertise.as_deref().filter(|s| !s.trim().is_empty())
                && let Err(err) = validate_advertise(addr)
            {
                send_error(&mut socket, req_id, format!("advertise 地址无效: {err}")).await;
                return;
            }
            handle_register(
                state,
                socket,
                peer,
                req_id,
                node_uid,
                node_id,
                node_key,
                listen_port,
                advertise,
                current_token,
                capabilities,
            )
            .await;
        }
        NodeMessage::Lookup { token, node_id } => {
            if !authenticate(&state.auth, &current_token, peer.ip(), &token, req_id, &mut socket)
                .await
            {
                return;
            }
            handle_lookup(&state, socket, &node_id, req_id).await;
        }
        NodeMessage::Authorize { token, source_node, node_key, target_node, target_port } => {
            if !authenticate(&state.auth, &current_token, peer.ip(), &token, req_id, &mut socket)
                .await
            {
                return;
            }
            let Some(source) =
                verify_source_identity(&state, &mut socket, peer, req_id, &source_node, &node_key)
                    .await
            else {
                return;
            };
            handle_authorize(&state, socket, req_id, source, target_node, target_port).await;
        }
        NodeMessage::ListChrome { token, source_node, node_key } => {
            if !authenticate(&state.auth, &current_token, peer.ip(), &token, req_id, &mut socket)
                .await
            {
                return;
            }
            let Some(source) =
                verify_source_identity(&state, &mut socket, peer, req_id, &source_node, &node_key)
                    .await
            else {
                return;
            };
            handle_list_chrome(&state, socket, req_id, &source.node_id).await;
        }
        NodeMessage::CookieRefresh {
            token,
            source_node,
            node_key,
            target_node,
            sent_at,
            nonce,
        } => {
            if !authenticate(&state.auth, &current_token, peer.ip(), &token, req_id, &mut socket)
                .await
            {
                return;
            }
            let Some(source) =
                verify_source_identity(&state, &mut socket, peer, req_id, &source_node, &node_key)
                    .await
            else {
                return;
            };
            if let Err(message) = accept_refresh_nonce(&state, &nonce, sent_at).await {
                send_error(&mut socket, req_id, message).await;
                return;
            }
            handle_cookie_refresh(&state, socket, req_id, &source, target_node).await;
        }
        NodeMessage::RelayOpen {
            token,
            source_node,
            node_key,
            target_node,
            target_port,
            grant,
        } => {
            if !authenticate(&state.auth, &current_token, peer.ip(), &token, req_id, &mut socket)
                .await
            {
                return;
            }
            handle_relay_open(
                state,
                socket,
                req_id,
                source_node,
                node_key,
                target_node,
                target_port,
                grant,
            )
            .await;
        }
        NodeMessage::RelayJoin { token, stream_id, node_id } => {
            if !authenticate(&state.auth, &current_token, peer.ip(), &token, req_id, &mut socket)
                .await
            {
                return;
            }
            handle_relay_join(&state, socket, req_id, &stream_id, &node_id).await;
        }
        NodeMessage::Connect { token, source_node, node_key, target_port, grant } => {
            if !authenticate(&state.auth, &current_token, peer.ip(), &token, req_id, &mut socket)
                .await
            {
                return;
            }
            handle_connect(&state, socket, req_id, source_node, node_key, target_port, grant).await;
        }
        _ => {
            let _ = send_error(&mut socket, req_id, "不支持的首条消息").await;
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "节点协议握手处理函数参数来自消息字段，拆分结构体反而增加调用噪音"
)]
#[allow(clippy::too_many_lines)]
async fn handle_enroll(
    state: &HubState,
    mut socket: TcpStream,
    peer: SocketAddr,
    req_id: Option<&str>,
    node_uid: String,
    node_id: String,
    description: String,
    node_key: String,
    listen_port: u16,
    advertise: Option<String>,
) {
    let path = state.nodes_path.as_path();
    let peer_ip = peer.ip();
    if state.enroll_limiter.is_blocked(peer_ip) || state.enroll_request_limiter.is_blocked(peer_ip)
    {
        let _ = write_reply(
            &mut socket,
            req_id,
            &NodeMessage::EnrollRejected {
                message: "加入申请过于频繁，请稍后重试".to_string()
            },
        )
        .await;
        return;
    }
    state.enroll_request_limiter.record_request(peer_ip);
    if let Err(err) = enroll::validate_node_uid(&node_uid) {
        state.enroll_limiter.record_failure(peer.ip());
        let _ = write_reply(
            &mut socket,
            req_id,
            &NodeMessage::EnrollRejected { message: err.to_string() },
        )
        .await;
        return;
    }
    if let Err(err) = enroll::validate_node_id(&node_id) {
        state.enroll_limiter.record_failure(peer.ip());
        let _ = write_reply(
            &mut socket,
            req_id,
            &NodeMessage::EnrollRejected { message: err.to_string() },
        )
        .await;
        return;
    }
    if let Err(err) = validate_member_display_name(state, &node_id) {
        state.enroll_limiter.record_failure(peer.ip());
        let _ =
            write_reply(&mut socket, req_id, &NodeMessage::EnrollRejected { message: err }).await;
        return;
    }
    if let Err(err) = enroll::validate_node_key(&node_key) {
        state.enroll_limiter.record_failure(peer.ip());
        let _ = write_reply(
            &mut socket,
            req_id,
            &NodeMessage::EnrollRejected { message: err.to_string() },
        )
        .await;
        return;
    }
    if listen_port == 0 {
        state.enroll_limiter.record_failure(peer.ip());
        let _ = write_reply(
            &mut socket,
            req_id,
            &NodeMessage::EnrollRejected { message: "listen_port 无效".to_string() },
        )
        .await;
        return;
    }
    if let Some(addr) = advertise.as_deref().filter(|s| !s.trim().is_empty())
        && let Err(err) = validate_advertise(addr)
    {
        state.enroll_limiter.record_failure(peer.ip());
        let _ = write_reply(
            &mut socket,
            req_id,
            &NodeMessage::EnrollRejected { message: format!("advertise 地址无效: {err}") },
        )
        .await;
        return;
    }
    // 格式合法的申请（含 pending 重试）不累计“非法申请”计数，避免合法重试/同 NAT 多节点被误封；
    // 总请求速率仍由 enroll_request_limiter 约束。
    let decision = enroll::submit_enrollment(
        path,
        &node_uid,
        &node_id,
        &node_key,
        listen_port,
        advertise.as_deref(),
        &peer.ip().to_string(),
        &description,
    );
    let response = match decision {
        Ok(EnrollmentDecision::Pending) => {
            log(
                &format!("hub {}", state.hub_id),
                &format!(
                    "节点 {node_id}（{node_uid}）申请加入，等待批准（在 hub 上执行 `abx hub approve {node_id}`）"
                ),
            );
            NodeMessage::EnrollPending { node_id: node_id.clone() }
        }
        Ok(EnrollmentDecision::Approved) => NodeMessage::EnrollOk {
            node_id: node_id.clone(),
            token: state.current_token(),
            hub_id: state.hub_id.clone(),
            hub_uid: state.hub_uid.clone(),
        },
        Ok(EnrollmentDecision::Rejected(message)) => {
            log(&format!("hub {}", state.hub_id), &format!("拒绝节点 {node_id} 加入: {message}"));
            NodeMessage::EnrollRejected { message }
        }
        Err(err) => {
            let message = err.to_string();
            log(&format!("hub {}", state.hub_id), &format!("拒绝节点 {node_id} 加入: {message}"));
            NodeMessage::EnrollRejected { message }
        }
    };
    let _ = write_reply(&mut socket, req_id, &response).await;
}

#[expect(
    clippy::too_many_arguments,
    reason = "节点协议握手处理函数参数来自消息字段，拆分结构体反而增加调用噪音"
)]
#[expect(clippy::too_many_lines, reason = "注册处理包含身份校验、审批登记与欢迎响应")]
async fn handle_register(
    state: Arc<HubState>,
    socket: TcpStream,
    peer: SocketAddr,
    req_id: Option<&str>,
    node_uid: String,
    node_id: String,
    node_key: String,
    listen_port: u16,
    advertise: Option<String>,
    session_token: String,
    capabilities: Vec<String>,
) {
    let mut shutdown_rx = state.shutdown_tx.subscribe();
    let direct_addr = advertise
        .filter(|s| !s.trim().is_empty())
        .or_else(|| Some(SocketAddr::new(peer.ip(), listen_port).to_string()));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn_id = state.next_conn.fetch_add(1, Ordering::Relaxed);
    let previous = state.nodes.lock().await.insert(
        node_uid.clone(),
        NodeEntry { direct_addr: direct_addr.clone(), tx: tx.clone(), conn_id, capabilities },
    );
    if previous.is_some() {
        log(
            &format!("hub {}", state.hub_id),
            &format!("节点 {node_id}（{node_uid}）重复注册，已由新连接顶替旧连接"),
        );
    }
    let (mut reader, mut writer) = socket.into_split();
    if write_reply(
        &mut writer,
        req_id,
        &NodeMessage::RegisterOk {
            node_id: node_id.clone(),
            hub_id: state.hub_id.clone(),
            hub_uid: state.hub_uid.clone(),
        },
    )
    .await
    .is_err()
    {
        remove_node_if_current(&state, &node_uid, conn_id).await;
        return;
    }
    let scope = format!("hub {}", state.hub_id);
    log(
        &scope,
        &format!(
            "节点上线 {node_id}（{node_uid}） direct={}",
            direct_addr.as_deref().unwrap_or("-")
        ),
    );
    let mut last_seen = Instant::now();
    let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;
    let mut registry_ticker = tokio::time::interval(Duration::from_secs(5));
    registry_ticker.tick().await;
    loop {
        tokio::select! {
            outbound = rx.recv() => {
                let Some(msg) = outbound else { break };
                if write_message(&mut writer, &msg).await.is_err() {
                    break;
                }
            }
            incoming = read_message(&mut reader) => {
                match incoming {
                    Ok(Some(NodeMessage::RelayFailed { stream_id, grant_required, message })) => {
                        last_seen = Instant::now();
                        let mut pending = state.pending_relays.lock().await;
                        if pending.get(&stream_id).is_some_and(|entry| entry.target_node == node_uid)
                            && let Some(entry) = pending.remove(&stream_id) {
                                let _ = entry.tx.send(Err(RelayFailure {
                                    message,
                                    grant_required: grant_required.unwrap_or(false),
                                }));
                            }
                    }
                    Ok(Some(NodeMessage::Ping)) => {
                        last_seen = Instant::now();
                        let _ = tx.send(NodeMessage::Pong);
                    }
                    Ok(Some(msg @ (NodeMessage::AccessDecision { .. } | NodeMessage::AccessProbeResult { .. }))) => {
                        last_seen = Instant::now();
                        let request_id = match &msg {
                            NodeMessage::AccessDecision { request_id, .. }
                            | NodeMessage::AccessProbeResult { request_id, .. } => request_id.clone(),
                            _ => String::new(),
                        };
                        let mut queries = state.pending_queries.lock().await;
                        if let Some(entry) = queries.get(&request_id)
                            && entry.target_node == node_uid
                            && let Some(entry) = queries.remove(&request_id)
                        {
                            let _ = entry.tx.send(Ok(msg));
                        }
                    }
                    Ok(Some(NodeMessage::CookieRefreshOk { request_id, cookies, generated_at })) => {
                        last_seen = Instant::now();
                        complete_cookie_refresh(
                            &state,
                            &node_uid,
                            &request_id,
                            Ok((cookies, generated_at)),
                        )
                        .await;
                    }
                    Ok(Some(NodeMessage::CookieRefreshFailed { request_id, message })) => {
                        last_seen = Instant::now();
                        complete_cookie_refresh(
                            &state,
                            &node_uid,
                            &request_id,
                            Err(message),
                        )
                        .await;
                    }
                    Ok(Some(_)) => {
                        last_seen = Instant::now();
                    }
                    Ok(None) => break,
                    Err(err) => {
                        log(&scope, &format!("节点 {node_id} 控制连接读取失败: {err:#}"));
                        break;
                    }
                }
            }
            _ = ticker.tick() => {
                if last_seen.elapsed() > HEARTBEAT_TIMEOUT {
                    log(&scope, &format!("节点 {node_id} 控制连接心跳超时，断开"));
                    break;
                }
                let _ = tx.send(NodeMessage::Ping);
            }
            _ = registry_ticker.tick() => {
                if let Err(reason) = enroll::registration_allowed_with_key(&state.nodes_path, &node_uid, &node_key)
                    .unwrap_or_else(|err| Err(err.to_string()))
                {
                    log(&scope, &format!("节点 {node_id} 审批状态失效，断开连接: {reason}"));
                    break;
                }
                if state.current_token() != session_token {
                    log(&scope, &format!("网络 token 已轮换，断开节点 {node_id} 以重新获取"));
                    break;
                }
            }
            () = wait_shutdown(&mut shutdown_rx) => break,
        }
    }
    let removed = remove_node_if_current(&state, &node_uid, conn_id).await;
    if removed {
        fail_pending_for_node(&state, &node_uid, "目标节点已离线").await;
        fail_pending_queries_for_node(&state, &node_uid).await;
        fail_pending_cookie_refreshes_for_node(&state, &node_uid).await;
    }
    log(&scope, &format!("节点下线 {node_id}"));
}

async fn wait_shutdown(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            return;
        }
    }
}

async fn remove_node_if_current(state: &HubState, node_id: &str, conn_id: u64) -> bool {
    let mut nodes = state.nodes.lock().await;
    if nodes.get(node_id).is_some_and(|entry| entry.conn_id == conn_id) {
        nodes.remove(node_id);
        return true;
    }
    false
}

async fn fail_pending_queries_for_node(state: &HubState, node_id: &str) {
    let mut pending = state.pending_queries.lock().await;
    let ids: Vec<String> = pending
        .iter()
        .filter(|(_, entry)| entry.target_node == node_id)
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        if let Some(entry) = pending.remove(&id) {
            let _ = entry.tx.send(Err("目标节点已离线".to_string()));
        }
    }
}

async fn fail_pending_cookie_refreshes_for_node(state: &HubState, node_id: &str) {
    let mut pending = state.pending_cookie_refreshes.lock().await;
    let ids: Vec<String> = pending
        .iter()
        .filter(|(_, entry)| entry.target_node == node_id)
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        if let Some(entry) = pending.remove(&id) {
            let _ = entry.tx.send(Err("目标节点已离线".to_string()));
        }
    }
}

async fn fail_pending_for_node(state: &HubState, node_id: &str, message: &str) {
    let mut pending = state.pending_relays.lock().await;
    let ids: Vec<String> = pending
        .iter()
        .filter(|(_, entry)| entry.target_node == node_id)
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        if let Some(entry) = pending.remove(&id) {
            let _ = entry.tx.send(Err(RelayFailure::plain(message)));
        }
    }
}

/// 经 hub 校验后的发起节点身份与登记密钥摘要。
struct VerifiedSource {
    node_id: String,
    display_name: String,
    key_hash: String,
}

/// 校验 `source_node = "hub"` 的本机来源：必须来自回环地址，且携带与 hub 自身派生身份
/// 一致的 `node_key`。返回的错误码用于直接回包（`Forbidden` / `InvalidIdentity`）。
fn check_hub_source_identity(
    peer_ip: IpAddr,
    node_key: &str,
    expected_key_hash: &str,
) -> Result<(), (ErrorCode, &'static str)> {
    if !peer_ip.is_loopback() {
        return Err((ErrorCode::Forbidden, "hub 本机身份仅允许来自回环地址"));
    }
    let key = node_key.trim();
    if key.is_empty()
        || expected_key_hash.is_empty()
        || !token_matches(expected_key_hash, &enroll::key_hash(key))
    {
        return Err((ErrorCode::InvalidIdentity, "hub 本机身份密钥校验失败"));
    }
    Ok(())
}

fn is_hub_identity(state: &HubState, selector: &str) -> bool {
    let selector = selector.trim();
    selector == "hub" || selector == state.hub_uid || selector == state.hub_id
}

/// 成员节点的显示名不能占用 hub 保留名或与当前 hub 显示名冲突，否则选择器会优先解析到 hub。
fn validate_member_display_name(state: &HubState, node_id: &str) -> Result<(), String> {
    let id = node_id.trim();
    if id == "hub" {
        return Err("节点名 `hub` 为 hub 保留名，请修改本节点 [node].id".to_string());
    }
    if !state.hub_id.trim().is_empty() && id == state.hub_id.trim() {
        return Err(format!(
            "节点名 `{id}` 与 hub 当前显示名冲突，请修改本节点 [node].id 或 hub 的显示名"
        ));
    }
    Ok(())
}

/// 将用户/协议传入的节点选择器（uid、当前显示名或 `hub` 别名）解析为稳定 uid 与显示名。
fn resolve_node_selector(state: &HubState, selector: &str) -> Result<(String, String), String> {
    let selector = selector.trim();
    if selector.is_empty() {
        return Err("节点选择器不能为空".to_string());
    }
    if is_hub_identity(state, selector) {
        return Ok((state.hub_uid.clone(), state.hub_id.clone()));
    }
    if let Ok(registry) = enroll::load(&state.nodes_path) {
        if let Some(record) =
            registry.nodes.iter().find(|r| !r.node_uid.is_empty() && r.node_uid == selector)
        {
            return Ok((record.node_uid.clone(), record.node_id.clone()));
        }
        let matches: Vec<_> = registry.nodes.iter().filter(|r| r.node_id == selector).collect();
        match matches.as_slice() {
            [] => {}
            [record] => {
                let uid = if record.node_uid.is_empty() {
                    record.node_id.clone()
                } else {
                    record.node_uid.clone()
                };
                return Ok((uid, record.node_id.clone()));
            }
            _ => {
                return Err(format!(
                    "节点选择器 `{selector}` 匹配到多个已登记节点，请改用稳定 uid"
                ));
            }
        }
    }
    Ok((selector.to_string(), selector.to_string()))
}

async fn verify_source_identity(
    state: &HubState,
    socket: &mut TcpStream,
    peer: SocketAddr,
    req_id: Option<&str>,
    source_node: &str,
    node_key: &str,
) -> Option<VerifiedSource> {
    if source_node == "hub" || source_node == state.hub_uid {
        return match check_hub_source_identity(peer.ip(), node_key, &state.hub_key_hash) {
            Ok(()) => Some(VerifiedSource {
                node_id: state.hub_uid.clone(),
                display_name: state.hub_id.clone(),
                key_hash: state.hub_key_hash.clone(),
            }),
            Err((code, message)) => {
                let _ = send_error_code(socket, req_id, code, message).await;
                None
            }
        };
    }
    if let Err(err) = enroll::validate_node_uid(source_node) {
        let _ = send_error_code(socket, req_id, ErrorCode::InvalidIdentity, err.to_string()).await;
        return None;
    }
    match enroll::registration_allowed_with_key(&state.nodes_path, source_node, node_key)
        .unwrap_or_else(|err| Err(err.to_string()))
    {
        Ok(()) => match enroll::approved_key_hash(&state.nodes_path, source_node) {
            Ok(Some(key_hash)) => {
                let display_name = enroll::approved_display_name(&state.nodes_path, source_node)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| source_node.to_string());
                Some(VerifiedSource { node_id: source_node.to_string(), display_name, key_hash })
            }
            Ok(None) => {
                let _ = send_error_code(
                    socket,
                    req_id,
                    ErrorCode::InvalidIdentity,
                    format!("节点 `{source_node}` 未处于已批准状态"),
                )
                .await;
                None
            }
            Err(err) => {
                let _ =
                    send_error_code(socket, req_id, ErrorCode::InvalidIdentity, err.to_string())
                        .await;
                None
            }
        },
        Err(reason) => {
            let _ = send_error_code(socket, req_id, ErrorCode::InvalidIdentity, reason).await;
            None
        }
    }
}

#[expect(clippy::too_many_lines, reason = "授权处理覆盖 hub 自身与向目标节点转发两条分支")]
async fn handle_authorize(
    state: &HubState,
    mut socket: TcpStream,
    req_id: Option<&str>,
    source: VerifiedSource,
    target_node: String,
    target_port: u16,
) {
    let VerifiedSource { node_id: source_node, key_hash: source_key_hash, .. } = source;
    if target_port == 0 {
        send_error(&mut socket, req_id, "target_port 无效").await;
        return;
    }
    let (target_uid, target_display) = match resolve_node_selector(state, &target_node) {
        Ok(target) => target,
        Err(message) => {
            send_error(&mut socket, req_id, message).await;
            return;
        }
    };
    let target_is_self = target_uid == state.hub_uid;
    if target_is_self {
        let access =
            current_access_policy(state.token_path.as_deref(), &state.policy, &state.allowed_ports);
        match access.policy.decide(None, &source_node, target_port, &access.allowed_ports) {
            Ok(()) => match state.grants.issue(None, &source_node, &source_key_hash, target_port) {
                Ok((grant, expires_in_secs)) => {
                    let _ = write_reply(
                        &mut socket,
                        req_id,
                        &NodeMessage::AuthorizeOk { grant, expires_in_secs },
                    )
                    .await;
                }
                Err(message) => {
                    send_error(&mut socket, req_id, message).await;
                }
            },
            Err(message) => {
                send_error_code(&mut socket, req_id, ErrorCode::Forbidden, message).await;
            }
        }
        return;
    }
    state.prune_expired_queries().await;
    let target_tx = {
        let nodes = state.nodes.lock().await;
        nodes.get(&target_uid).map(|entry| entry.tx.clone())
    };
    let Some(target_tx) = target_tx else {
        send_error(&mut socket, req_id, format!("目标节点不在线: {target_display}")).await;
        return;
    };
    let request_id = match random_stream_id() {
        Ok(id) => id,
        Err(err) => {
            send_error(&mut socket, req_id, err.to_string()).await;
            return;
        }
    };
    let (tx, rx) = oneshot::channel();
    state.pending_queries.lock().await.insert(
        request_id.clone(),
        PendingQuery {
            target_node: target_uid.clone(),
            tx,
            expires_at: Instant::now() + HANDSHAKE_TIMEOUT,
        },
    );
    if target_tx
        .send(NodeMessage::AccessRequest {
            request_id: request_id.clone(),
            source_node,
            source_key_hash,
            target_port,
        })
        .is_err()
    {
        state.pending_queries.lock().await.remove(&request_id);
        send_error(&mut socket, req_id, format!("目标节点控制连接不可用: {target_display}")).await;
        return;
    }
    let outcome = tokio::time::timeout(HANDSHAKE_TIMEOUT, rx).await;
    match outcome {
        Ok(Ok(Ok(NodeMessage::AccessDecision {
            allowed: true,
            grant: Some(grant),
            expires_in_secs,
            ..
        }))) => {
            let _ = write_reply(
                &mut socket,
                req_id,
                &NodeMessage::AuthorizeOk { grant, expires_in_secs },
            )
            .await;
        }
        Ok(Ok(Ok(NodeMessage::AccessDecision { allowed: false, message, .. }))) => {
            let message = message.unwrap_or_else(|| "目标节点拒绝访问".to_string());
            send_error_code(&mut socket, req_id, ErrorCode::Forbidden, message).await;
        }
        Ok(Ok(Ok(other))) => {
            send_error(&mut socket, req_id, format!("目标节点返回了意外消息: {other:?}")).await;
        }
        Ok(Ok(Err(message))) => {
            send_error(&mut socket, req_id, message).await;
        }
        Ok(Err(_)) => {
            send_error(&mut socket, req_id, "目标节点授权请求已取消").await;
        }
        Err(_) => {
            state.pending_queries.lock().await.remove(&request_id);
            send_error(&mut socket, req_id, "等待目标节点授权超时").await;
        }
    }
}

/// 补拉控制帧允许的时钟偏移（秒）。超过该窗口的请求直接拒绝。
const COOKIE_REFRESH_MAX_SKEW_SECS: i64 = 120;
/// nonce 去重窗口，略大于请求最大等待时间，避免长请求期间 nonce 被清理后重放。
const COOKIE_REFRESH_NONCE_WINDOW: Duration = Duration::from_secs(300);

async fn accept_refresh_nonce(state: &HubState, nonce: &str, sent_at: i64) -> Result<(), String> {
    if nonce.len() < 16 || nonce.len() > 128 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("补拉请求 nonce 非法".to_string());
    }
    let now = crate::sync::unix_now();
    if sent_at <= 0 || now.saturating_sub(sent_at).abs() > COOKIE_REFRESH_MAX_SKEW_SECS {
        return Err("补拉请求已过期（检查两端时钟）".to_string());
    }
    let mut nonces = state.recent_refresh_nonces.lock().await;
    nonces.retain(|_, at: &mut Instant| at.elapsed() < COOKIE_REFRESH_NONCE_WINDOW);
    if nonces.contains_key(nonce) {
        return Err("补拉请求 nonce 已使用（疑似重放）".to_string());
    }
    nonces.insert(nonce.to_string(), Instant::now());
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "补拉处理包含 hub 自身、远端节点、能力门、在途合并与超时分支，拆开会丢失状态上下文"
)]
async fn handle_cookie_refresh(
    state: &HubState,
    mut socket: TcpStream,
    req_id: Option<&str>,
    source: &VerifiedSource,
    target_node: String,
) {
    let (target_uid, target_display) = match resolve_node_selector(state, &target_node) {
        Ok(target) => target,
        Err(message) => {
            send_error(&mut socket, req_id, message).await;
            return;
        }
    };
    if target_uid == state.hub_uid {
        let Some(handle) = state.source_refresh.clone() else {
            send_error(&mut socket, req_id, "hub 未运行 cookie source worker").await;
            return;
        };
        {
            let mut inflight = state.hub_refresh_inflight.lock().await;
            if *inflight {
                drop(inflight);
                send_error(&mut socket, req_id, "hub 自身已有补拉请求在进行中").await;
                return;
            }
            *inflight = true;
        }
        let outcome = handle
            .request_refresh(crate::cookie_watch::RefreshRequest {
                requester_uid: source.node_id.clone(),
                requester_node_id: source.display_name.clone(),
                hub_uid: state.hub_uid.clone(),
            })
            .await;
        *state.hub_refresh_inflight.lock().await = false;
        let reply = match outcome {
            Ok(outcome) => NodeMessage::CookieRefreshOk {
                request_id: req_id.unwrap_or_default().to_string(),
                cookies: outcome.cookies,
                generated_at: outcome.generated_at,
            },
            Err(err) => NodeMessage::CookieRefreshFailed {
                request_id: req_id.unwrap_or_default().to_string(),
                message: format!("{err:#}"),
            },
        };
        let _ = write_reply(&mut socket, req_id, &reply).await;
        return;
    }
    state.prune_expired_queries().await;
    let target = {
        let nodes = state.nodes.lock().await;
        nodes.get(&target_uid).map(|entry| (entry.tx.clone(), entry.capabilities.clone()))
    };
    let Some((target_tx, capabilities)) = target else {
        send_error(&mut socket, req_id, format!("目标节点不在线: {target_display}")).await;
        return;
    };
    if !capabilities.iter().any(|cap| cap == abx_core::NODE_CAP_COOKIE_REFRESH) {
        send_error(
            &mut socket,
            req_id,
            format!("目标节点 `{target_display}` 版本过旧，不支持 cookie 补拉；请升级 source 节点"),
        )
        .await;
        return;
    }
    let request_id = match random_stream_id() {
        Ok(id) => id,
        Err(err) => {
            send_error(&mut socket, req_id, err.to_string()).await;
            return;
        }
    };
    let (tx, rx) = oneshot::channel();
    {
        let mut pending = state.pending_cookie_refreshes.lock().await;
        // 检查与插入在同一把锁内完成，避免两个并发请求同时通过“无在途”检查。
        if pending
            .values()
            .any(|entry| entry.target_node == target_uid && entry.expires_at > Instant::now())
        {
            drop(pending);
            send_error(
                &mut socket,
                req_id,
                format!("目标节点 `{target_display}` 已有补拉请求在进行中，请稍后重试"),
            )
            .await;
            return;
        }
        pending.insert(
            request_id.clone(),
            PendingCookieRefresh {
                target_node: target_uid.clone(),
                tx,
                expires_at: Instant::now() + HANDSHAKE_TIMEOUT.max(Duration::from_secs(65)),
            },
        );
    }
    if target_tx
        .send(NodeMessage::CookieRefreshRequest {
            request_id: request_id.clone(),
            requester_uid: source.node_id.clone(),
            requester_node_id: source.display_name.clone(),
            hub_uid: state.hub_uid.clone(),
        })
        .is_err()
    {
        state.pending_cookie_refreshes.lock().await.remove(&request_id);
        send_error(&mut socket, req_id, format!("目标节点控制连接不可用: {target_display}")).await;
        return;
    }
    // 请求方断连时不能等到 65 秒超时才清理 pending；同时监听 socket 可读。
    let mut wait = Box::pin(tokio::time::timeout(Duration::from_secs(65), rx));
    let mut response = None;
    tokio::select! {
        result = &mut wait => response = Some(result),
        () = wait_for_peer_disconnect(&mut socket) => {}
    }
    let Some(result) = response else {
        state.pending_cookie_refreshes.lock().await.remove(&request_id);
        return;
    };
    match result {
        Ok(Ok(Ok((cookies, generated_at)))) => {
            let reply = NodeMessage::CookieRefreshOk {
                request_id: request_id.clone(),
                cookies,
                generated_at,
            };
            let _ = write_reply(&mut socket, req_id, &reply).await;
        }
        Ok(Ok(Err(message))) => {
            let _ = write_reply(
                &mut socket,
                req_id,
                &NodeMessage::CookieRefreshFailed { request_id: request_id.clone(), message },
            )
            .await;
        }
        Ok(Err(_)) => {
            state.pending_cookie_refreshes.lock().await.remove(&request_id);
            let _ = send_error(&mut socket, req_id, "目标节点补拉请求已取消").await;
        }
        Err(_) => {
            state.pending_cookie_refreshes.lock().await.remove(&request_id);
            send_error(&mut socket, req_id, "等待目标节点补拉超时").await;
        }
    }
}

/// 等待对端关闭连接；读到数据（协议上不应出现）时继续等待。
async fn wait_for_peer_disconnect(socket: &mut TcpStream) {
    loop {
        if socket.readable().await.is_err() {
            return;
        }
        let mut probe = [0_u8; 1];
        match socket.try_read(&mut probe) {
            Ok(0) => return,
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
    }
}

async fn complete_cookie_refresh(
    state: &HubState,
    node_uid: &str,
    request_id: &str,
    result: Result<(usize, i64), String>,
) {
    let mut pending = state.pending_cookie_refreshes.lock().await;
    if let Some(entry) = pending.get(request_id)
        && entry.target_node == node_uid
        && let Some(entry) = pending.remove(request_id)
    {
        let _ = entry.tx.send(result);
    }
}

async fn probe_local_port(port: u16) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_millis(300), TcpStream::connect(("127.0.0.1", port)))
            .await,
        Ok(Ok(_))
    )
}

async fn query_node_probe(
    state: &HubState,
    target_node: &str,
    target_tx: &mpsc::UnboundedSender<NodeMessage>,
    source_node: &str,
) -> Result<NodeMessage, String> {
    let request_id = random_stream_id().map_err(|err| format!("生成请求 id 失败: {err:#}"))?;
    let (tx, rx) = oneshot::channel();
    state.pending_queries.lock().await.insert(
        request_id.clone(),
        PendingQuery {
            target_node: target_node.to_string(),
            tx,
            expires_at: Instant::now() + HANDSHAKE_TIMEOUT,
        },
    );
    if target_tx
        .send(NodeMessage::AccessProbe {
            request_id: request_id.clone(),
            source_node: source_node.to_string(),
        })
        .is_err()
    {
        state.pending_queries.lock().await.remove(&request_id);
        return Err(format!("目标节点控制连接不可用: {target_node}"));
    }
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, rx).await {
        Ok(Ok(Ok(msg))) => Ok(msg),
        Ok(Ok(Err(message))) => Err(message),
        Ok(Err(_)) => Err("Chrome 探测请求已取消".to_string()),
        Err(_) => {
            state.pending_queries.lock().await.remove(&request_id);
            Err("等待目标节点 Chrome 探测超时".to_string())
        }
    }
}

async fn handle_list_chrome(
    state: &HubState,
    mut socket: TcpStream,
    req_id: Option<&str>,
    source_node: &str,
) {
    state.prune_expired_queries().await;
    let mut nodes_out: Vec<ChromeNodeInfo> = Vec::new();
    let access =
        current_access_policy(state.token_path.as_deref(), &state.policy, &state.allowed_ports);
    if source_node != state.hub_uid && source_node != "hub" {
        let chrome_port = access.policy.chrome_port;
        let decision = access.policy.decide(None, source_node, chrome_port, &access.allowed_ports);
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
        nodes_out.push(ChromeNodeInfo {
            node_id: "hub".to_string(),
            node_uid: state.hub_uid.clone(),
            description: state.hub_description(),
            online: true,
            allowed,
            chrome_port,
            chrome_listening,
            chrome_ws_path,
            message,
        });
    }
    let registry = enroll::load(&state.nodes_path).unwrap_or_default();
    let online_nodes: HashMap<String, mpsc::UnboundedSender<NodeMessage>> = {
        let nodes = state.nodes.lock().await;
        nodes.iter().map(|(id, entry)| (id.clone(), entry.tx.clone())).collect()
    };
    for record in registry.nodes {
        let record_uid = if record.node_uid.is_empty() {
            record.node_id.clone()
        } else {
            record.node_uid.clone()
        };
        if record.status != enroll::EnrollmentStatus::Approved
            || record_uid == source_node
            || record.node_id == source_node
            || record.node_id == "hub"
        {
            continue;
        }
        let tx = online_nodes.get(&record_uid);
        nodes_out.push(
            chrome_probe_entry(
                state,
                record.node_id,
                record_uid,
                record.description,
                tx,
                source_node,
            )
            .await,
        );
    }
    nodes_out.sort_by(|a, b| a.node_id.cmp(&b.node_id));
    let _ = write_reply(&mut socket, req_id, &NodeMessage::ListChromeOk { nodes: nodes_out }).await;
}

async fn chrome_probe_entry(
    state: &HubState,
    node_id: String,
    node_uid: String,
    description: String,
    tx: Option<&mpsc::UnboundedSender<NodeMessage>>,
    source_node: &str,
) -> ChromeNodeInfo {
    let Some(tx) = tx else {
        return ChromeNodeInfo {
            node_id,
            node_uid,
            description,
            online: false,
            allowed: false,
            chrome_port: 0,
            chrome_listening: false,
            chrome_ws_path: None,
            message: Some("节点离线".to_string()),
        };
    };
    match query_node_probe(state, &node_uid, tx, source_node).await {
        Ok(NodeMessage::AccessProbeResult {
            allowed,
            chrome_port,
            chrome_listening,
            chrome_ws_path,
            message,
            ..
        }) => ChromeNodeInfo {
            node_id,
            node_uid,
            description,
            online: true,
            allowed,
            chrome_port,
            chrome_listening,
            chrome_ws_path,
            message,
        },
        Ok(other) => ChromeNodeInfo {
            node_id,
            node_uid,
            description,
            online: true,
            allowed: false,
            chrome_port: 0,
            chrome_listening: false,
            chrome_ws_path: None,
            message: Some(format!("探测返回意外消息: {other:?}")),
        },
        Err(message) => ChromeNodeInfo {
            node_id,
            node_uid,
            description,
            online: true,
            allowed: false,
            chrome_port: 0,
            chrome_listening: false,
            chrome_ws_path: None,
            message: Some(message),
        },
    }
}

async fn handle_lookup(
    state: &HubState,
    mut socket: TcpStream,
    selector: &str,
    req_id: Option<&str>,
) {
    let selector = selector.trim();
    let resolved = if is_hub_identity(state, selector) {
        Some((state.hub_uid.clone(), state.hub_id.clone()))
    } else {
        match enroll::load(&state.nodes_path) {
            Ok(registry) => registry
                .nodes
                .iter()
                .find(|r| {
                    (!r.node_uid.is_empty() && r.node_uid == selector) || r.node_id == selector
                })
                .and_then(|record| {
                    let uid = record.node_uid.trim();
                    if uid.is_empty() {
                        return None;
                    }
                    Some((uid.to_string(), record.node_id.clone()))
                }),
            Err(_) => None,
        }
    };
    let Some((node_uid, node_id)) = resolved else {
        send_error(&mut socket, req_id, format!("未找到节点 `{selector}`")).await;
        return;
    };
    let (online, direct_addr) = if node_uid == state.hub_uid {
        (true, state.self_direct.clone())
    } else {
        let nodes = state.nodes.lock().await;
        match nodes.get(&node_uid) {
            Some(entry) => (true, entry.direct_addr.clone()),
            None => (false, None),
        }
    };
    let msg = NodeMessage::LookupOk { node_id, node_uid, online, direct_addr };
    let _ = write_reply(&mut socket, req_id, &msg).await;
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "中继打开需处理发起身份透传、授权、目标连接与错误回包"
)]
async fn handle_relay_open(
    state: Arc<HubState>,
    mut socket: TcpStream,
    req_id: Option<&str>,
    source_node: String,
    node_key: String,
    target_node: String,
    target_port: u16,
    grant: Option<String>,
) {
    state.prune_expired_relays().await;
    if target_port == 0 {
        send_error(&mut socket, req_id, "target_port 无效").await;
        return;
    }
    let (target_uid, target_display) = match resolve_node_selector(&state, &target_node) {
        Ok(target) => target,
        Err(message) => {
            send_error(&mut socket, req_id, message).await;
            return;
        }
    };
    if target_uid == state.hub_uid {
        let access =
            current_access_policy(state.token_path.as_deref(), &state.policy, &state.allowed_ports);
        if !port_allowed(&access.allowed_ports, target_port) {
            send_error(
                &mut socket,
                req_id,
                format!("目标端口 {target_port} 不在允许转发列表（[node].allowed_ports）"),
            )
            .await;
            return;
        }
        let policy = &access.policy;
        if policy.access == ChromeAccessMode::Allowlist && target_port != COOKIE_SINK_PORT {
            let Some(grant) = grant.as_deref().filter(|g| !g.trim().is_empty()) else {
                send_error_grant_required(
                    &mut socket,
                    req_id,
                    "hub 启用 chrome_access=allowlist，缺少 Chrome 访问 grant",
                )
                .await;
                return;
            };
            let pending =
                match state.grants.consume(grant, None, target_port, &source_node, &node_key) {
                    Ok(pending) => pending,
                    Err(message) => {
                        send_error_code(&mut socket, req_id, ErrorCode::Forbidden, message).await;
                        return;
                    }
                };
            if let Err(message) =
                policy.decide(None, &pending.source_node, target_port, &access.allowed_ports)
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
        let stream_id = match random_stream_id() {
            Ok(stream_id) => stream_id,
            Err(err) => {
                send_error(&mut socket, req_id, err.to_string()).await;
                return;
            }
        };
        if write_reply(&mut socket, req_id, &NodeMessage::RelayOpenOk { stream_id }).await.is_err()
        {
            return;
        }
        bridge_or_log(&mut socket, &mut target, &format!("hub {}", state.hub_id)).await;
        return;
    }
    let target_tx = {
        let nodes = state.nodes.lock().await;
        nodes.get(&target_uid).map(|entry| entry.tx.clone())
    };
    let Some(target_tx) = target_tx else {
        send_error(&mut socket, req_id, format!("目标节点不在线: {target_display}")).await;
        return;
    };
    let stream_id = match random_stream_id() {
        Ok(stream_id) => stream_id,
        Err(err) => {
            send_error(&mut socket, req_id, err.to_string()).await;
            return;
        }
    };
    let (join_tx, join_rx) = oneshot::channel();
    state.pending_relays.lock().await.insert(
        stream_id.clone(),
        PendingRelay {
            target_node: target_uid.clone(),
            tx: join_tx,
            expires_at: Instant::now() + RELAY_JOIN_TIMEOUT,
        },
    );
    if target_tx
        .send(NodeMessage::RelayRequest {
            stream_id: stream_id.clone(),
            source_node,
            node_key,
            target_port,
            grant,
        })
        .is_err()
    {
        state.pending_relays.lock().await.remove(&stream_id);
        send_error(&mut socket, req_id, format!("目标节点控制连接不可用: {target_display}")).await;
        return;
    }
    match tokio::time::timeout(RELAY_JOIN_TIMEOUT, join_rx).await {
        Ok(Ok(Ok(mut target_socket))) => {
            if write_reply(&mut socket, req_id, &NodeMessage::RelayOpenOk { stream_id })
                .await
                .is_err()
            {
                return;
            }
            bridge_or_log(&mut socket, &mut target_socket, &format!("hub {}", state.hub_id)).await;
        }
        Ok(Ok(Err(failure))) => {
            state.pending_relays.lock().await.remove(&stream_id);
            if failure.grant_required {
                send_error_grant_required(&mut socket, req_id, failure.message).await;
            } else {
                send_error(&mut socket, req_id, format!("目标节点中继失败: {}", failure.message))
                    .await;
            }
        }
        Ok(Err(_)) => {
            state.pending_relays.lock().await.remove(&stream_id);
            send_error(&mut socket, req_id, "目标节点中继连接已取消").await;
        }
        Err(_) => {
            state.pending_relays.lock().await.remove(&stream_id);
            send_error(&mut socket, req_id, format!("目标节点中继超时: {target_display}")).await;
        }
    }
}

async fn handle_relay_join(
    state: &HubState,
    mut socket: TcpStream,
    req_id: Option<&str>,
    stream_id: &str,
    node_id: &str,
) {
    let now = Instant::now();
    let outcome = {
        let mut pending = state.pending_relays.lock().await;
        pending.retain(|_, entry| entry.expires_at > now);
        match pending.get(stream_id) {
            Some(entry) if entry.target_node == node_id => pending
                .remove(stream_id)
                .map(|entry| entry.tx)
                .ok_or_else(|| format!("中继流不存在或已过期: {stream_id}")),
            Some(_) => Err("中继流不属于该节点".to_string()),
            None => Err(format!("中继流不存在或已过期: {stream_id}")),
        }
    };
    let join_tx = match outcome {
        Ok(join_tx) => join_tx,
        Err(message) => {
            let _ = send_error(&mut socket, req_id, message).await;
            // 明确关闭晚到/非法 RelayJoin 的连接，避免半开 socket 残留。
            let _ = socket.shutdown().await;
            return;
        }
    };
    if write_reply(
        &mut socket,
        req_id,
        &NodeMessage::RelayJoinOk { stream_id: stream_id.to_string() },
    )
    .await
    .is_err()
    {
        let _ = socket.shutdown().await;
        return;
    }
    if join_tx.send(Ok(socket)).is_err() {
        log("hub", &format!("中继流 {stream_id} 的发起方已超时，回收晚到的 RelayJoin 连接"));
    }
}

async fn handle_connect(
    state: &HubState,
    mut socket: TcpStream,
    req_id: Option<&str>,
    source_node: String,
    node_key: String,
    target_port: u16,
    grant: Option<String>,
) {
    if target_port == 0 {
        send_error(&mut socket, req_id, "target_port 无效").await;
        return;
    }
    let access =
        current_access_policy(state.token_path.as_deref(), &state.policy, &state.allowed_ports);
    if !port_allowed(&access.allowed_ports, target_port) {
        send_error(
            &mut socket,
            req_id,
            format!("目标端口 {target_port} 不在允许转发列表（[node].allowed_ports）"),
        )
        .await;
        return;
    }
    let policy = &access.policy;
    if policy.access == ChromeAccessMode::Allowlist && target_port != COOKIE_SINK_PORT {
        let Some(grant) = grant.as_deref().filter(|g| !g.trim().is_empty()) else {
            send_error_grant_required(
                &mut socket,
                req_id,
                "hub 启用 chrome_access=allowlist，缺少 Chrome 访问 grant",
            )
            .await;
            return;
        };
        let pending = match state.grants.consume(grant, None, target_port, &source_node, &node_key)
        {
            Ok(pending) => pending,
            Err(message) => {
                send_error_code(&mut socket, req_id, ErrorCode::Forbidden, message).await;
                return;
            }
        };
        if let Err(message) =
            policy.decide(None, &pending.source_node, target_port, &access.allowed_ports)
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
    bridge_or_log(&mut socket, &mut target, &format!("hub {}", state.hub_id)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn prune_expired_relays_removes_stale_entries() {
        let state = HubState::new(
            "hub".to_string(),
            "hub".to_string(),
            "tok".to_string(),
            enroll::key_hash("hub-identity-key"),
            None,
            Vec::new(),
            PathBuf::from("nodes.json"),
            None,
            ChromePolicy::default_allow(),
            None,
        );
        let (expired_tx, expired_rx) = oneshot::channel();
        state.pending_relays.lock().await.insert(
            "expired".to_string(),
            PendingRelay {
                target_node: "leaf".to_string(),
                tx: expired_tx,
                expires_at: Instant::now().checked_sub(Duration::from_secs(1)).unwrap(),
            },
        );
        let (fresh_tx, _fresh_rx) = oneshot::channel();
        state.pending_relays.lock().await.insert(
            "fresh".to_string(),
            PendingRelay {
                target_node: "leaf".to_string(),
                tx: fresh_tx,
                expires_at: Instant::now() + Duration::from_secs(60),
            },
        );
        state.prune_expired_relays().await;
        let pending = state.pending_relays.lock().await;
        assert!(!pending.contains_key("expired"));
        assert!(pending.contains_key("fresh"));
        drop(pending);
        assert!(expired_rx.await.is_err(), "过期条目的等待方应收到取消");
    }

    #[test]
    fn hub_source_identity_requires_loopback_and_nonempty_matching_key() {
        let key = "derived-hub-key";
        let expected = enroll::key_hash(key);
        assert!(check_hub_source_identity("127.0.0.1".parse().unwrap(), key, &expected).is_ok());
        assert!(check_hub_source_identity("::1".parse().unwrap(), key, &expected).is_ok());

        let err =
            check_hub_source_identity("10.0.0.8".parse().unwrap(), key, &expected).unwrap_err();
        assert_eq!(err.0, ErrorCode::Forbidden);

        let err =
            check_hub_source_identity("127.0.0.1".parse().unwrap(), "", &expected).unwrap_err();
        assert_eq!(err.0, ErrorCode::InvalidIdentity);
        let err = check_hub_source_identity("127.0.0.1".parse().unwrap(), "wrong", &expected)
            .unwrap_err();
        assert_eq!(err.0, ErrorCode::InvalidIdentity);
        let err = check_hub_source_identity("127.0.0.1".parse().unwrap(), key, "").unwrap_err();
        assert_eq!(err.0, ErrorCode::InvalidIdentity);
    }
}
