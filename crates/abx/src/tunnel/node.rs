//! node：监听直连请求，并主动连接 hub 维护控制连接（注册 / 中继回连 / 心跳）。

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use abx_core::{ErrorCode, NodeMessage};
use anyhow::{Context, Result, anyhow};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};

use super::client::serve_local_forwarder_with_token_state;
use super::{
    AuthLimiter, CookieForward, HANDSHAKE_TIMEOUT, HEARTBEAT_INTERVAL, HEARTBEAT_TIMEOUT,
    MAX_CONNECTIONS, RECONNECT_MAX, RECONNECT_MIN, TCP_CONNECT_TIMEOUT, authenticate,
    bridge_or_log, connect_local, log, port_allowed, read_message, send_error, shutdown_signal,
    try_acquire_permit, validate_advertise, write_message,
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

/// 在阻塞线程池中按网络 token 刷新 agentcookie 配置与服务，失败时做短重试。
async fn refresh_cookie_secret(
    scope: &str,
    cookie_home: Option<&std::path::Path>,
    config_path: Option<&std::path::Path>,
    token: &str,
) {
    let (Some(home), Some(path)) = (cookie_home, config_path) else {
        return;
    };
    for attempt in 1..=3u32 {
        let home = home.to_path_buf();
        let path = path.to_path_buf();
        let token = token.to_string();
        let result = tokio::task::spawn_blocking(move || {
            crate::cookie_sync::refresh_cookie_sync_for_token(&home, &path, &token)
        })
        .await;
        match result {
            Ok(Ok(true)) => {
                log(
                    scope,
                    "已根据网络 token 自动更新 agentcookie shared_secret 并重启 cookie 服务",
                );
                return;
            }
            Ok(Ok(false)) => return,
            Ok(Err(err)) => {
                if attempt == 3 {
                    log(
                        scope,
                        &format!("自动更新 agentcookie shared_secret 失败（已重试 3 次）: {err:#}"),
                    );
                } else {
                    tokio::time::sleep(Duration::from_millis(300 * u64::from(attempt))).await;
                }
            }
            Err(err) => {
                if attempt == 3 {
                    log(scope, &format!("自动更新 agentcookie shared_secret 任务失败: {err}"));
                } else {
                    tokio::time::sleep(Duration::from_millis(300 * u64::from(attempt))).await;
                }
            }
        }
    }
}

/// 在阻塞线程池中持久化节点 token。
async fn persist_node_token_async(path: Option<PathBuf>, token: String) -> Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    tokio::task::spawn_blocking(move || crate::config::persist_node_token(&path, &token))
        .await
        .map_err(|err| anyhow!("保存节点 token 任务失败: {err}"))?
}

struct NodeState {
    token: Arc<RwLock<String>>,
    allowed_ports: Vec<u16>,
    auth: AuthLimiter,
    conn_limit: Arc<Semaphore>,
}

/// 运行普通 node 守护进程：监听直连请求，并主动连接 hub 注册/保持控制连接。
///
/// `allowed_ports` 是允许转发的本机 `127.0.0.1` 端口白名单。
///
/// # Errors
///
/// token / `node_id` 为空、`advertise` 非法、监听绑定失败等返回错误。
#[allow(clippy::too_many_arguments)]
pub async fn run_node(
    listen: SocketAddr,
    node_id: String,
    token: String,
    node_key: String,
    advertise: Option<String>,
    hub: SocketAddr,
    allowed_ports: Vec<u16>,
    config_path: Option<PathBuf>,
    cookie_home: Option<PathBuf>,
    cookie_forward: Option<CookieForward>,
) -> Result<()> {
    if node_key.trim().is_empty() {
        return Err(anyhow!(
            "缺少节点身份密钥：请执行 `abx init --as node --hub <HOST:PORT>` 自动生成 node_key"
        ));
    }
    if node_id.trim().is_empty() {
        return Err(anyhow!("node_id 不能为空（--id 或配置 [node].id）"));
    }
    if let Some(addr) = advertise.as_deref().filter(|s| !s.trim().is_empty()) {
        validate_advertise(addr)?;
    }
    let listener =
        TcpListener::bind(listen).await.with_context(|| format!("监听 {listen} 失败"))?;
    let local = listener.local_addr().context("获取监听地址失败")?;
    let scope = format!("node {node_id}");
    log(&scope, &format!("监听 {local}；允许转发端口 {allowed_ports:?}"));
    if !local.ip().is_loopback() {
        log(&scope, "提示：监听非回环地址；协议为明文 TCP，请仅在可信局域网 / WireGuard 使用");
    }
    if !token.trim().is_empty() && cookie_home.is_some() && config_path.is_some() {
        refresh_cookie_secret(&scope, cookie_home.as_deref(), config_path.as_deref(), &token).await;
    }
    let shutdown = shutdown_signal();
    serve_node_with_identity(
        listener,
        node_id,
        token,
        Some(node_key),
        advertise,
        hub,
        allowed_ports,
        config_path,
        cookie_home,
        cookie_forward,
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
        None,
        advertise,
        hub,
        allowed_ports,
        None,
        None,
        None,
        shutdown,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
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
    cookie_forward: Option<CookieForward>,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    let listen_port = listener.local_addr().context("获取监听地址失败")?.port();
    let token_state = Arc::new(RwLock::new(token));
    let state = Arc::new(NodeState {
        token: Arc::clone(&token_state),
        allowed_ports: allowed_ports.clone(),
        auth: AuthLimiter::new(),
        conn_limit: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
    });
    let accept_task = tokio::spawn(async move {
        serve_node_listener(listener, state).await;
    });
    let cookie_task = if let Some(forward) = cookie_forward {
        let listener = TcpListener::bind(forward.listen)
            .await
            .with_context(|| format!("监听 cookie 转发地址 {} 失败", forward.listen))?;
        let token_state = Arc::clone(&token_state);
        Some(tokio::spawn(async move {
            if let Err(err) = serve_local_forwarder_with_token_state(
                listener,
                hub,
                token_state,
                forward.target_node,
                forward.target_port,
                false,
            )
            .await
            {
                log("node", &format!("cookie 本地转发器退出: {err:#}"));
            }
        }))
    } else {
        None
    };
    let relay_limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let hub_task = {
        let advertise = advertise.filter(|s| !s.trim().is_empty());
        tokio::spawn(async move {
            maintain_hub_connection(
                hub,
                node_id,
                node_key.filter(|s| !s.trim().is_empty()),
                token_state,
                listen_port,
                advertise,
                allowed_ports,
                relay_limit,
                config_path,
                cookie_home,
            )
            .await;
        })
    };
    tokio::pin!(shutdown);
    shutdown.await;
    accept_task.abort();
    hub_task.abort();
    if let Some(task) = cookie_task {
        task.abort();
    }
    Ok(())
}

async fn serve_node_listener(listener: TcpListener, state: Arc<NodeState>) {
    loop {
        match listener.accept().await {
            Ok((socket, peer)) => {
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

async fn handle_node_connection(mut socket: TcpStream, peer: SocketAddr, state: Arc<NodeState>) {
    let first = match tokio::time::timeout(HANDSHAKE_TIMEOUT, read_message(&mut socket)).await {
        Ok(Ok(Some(msg))) => msg,
        Ok(Ok(None)) => return,
        Ok(Err(err)) => {
            log("node", &format!("{peer} 握手读取失败: {err:#}"));
            return;
        }
        Err(_) => {
            log("node", &format!("{peer} 握手超时"));
            return;
        }
    };
    match first {
        NodeMessage::Connect { token, target_port } => {
            let expected = state.token.read().map(|v| v.clone()).unwrap_or_default();
            if !authenticate(&state.auth, &expected, peer.ip(), &token, &mut socket).await {
                return;
            }
            if target_port == 0 {
                send_error(&mut socket, "target_port 无效").await;
                return;
            }
            if !port_allowed(&state.allowed_ports, target_port) {
                send_error(
                    &mut socket,
                    format!("目标端口 {target_port} 不在允许转发列表（[node].allowed_ports）"),
                )
                .await;
                return;
            }
            let mut target = match connect_local(target_port).await {
                Ok(stream) => stream,
                Err(err) => {
                    send_error(&mut socket, err.to_string()).await;
                    return;
                }
            };
            if write_message(&mut socket, &NodeMessage::ConnectOk).await.is_err() {
                return;
            }
            bridge_or_log(&mut socket, &mut target, "node 直连").await;
        }
        _ => send_error(&mut socket, "节点仅接受直连 Connect 握手").await,
    }
}

#[allow(clippy::too_many_arguments)]
async fn maintain_hub_connection(
    hub_addr: SocketAddr,
    node_id: String,
    node_key: Option<String>,
    token_state: Arc<RwLock<String>>,
    listen_port: u16,
    advertise: Option<String>,
    allowed_ports: Vec<u16>,
    relay_limit: Arc<Semaphore>,
    config_path: Option<PathBuf>,
    cookie_home: Option<PathBuf>,
) {
    let scope = format!("node {node_id}");
    let mut backoff = RECONNECT_MIN;
    loop {
        let started = Instant::now();
        let current = token_state.read().map(|v| v.clone()).unwrap_or_default();
        let outcome = if current.trim().is_empty() {
            match enroll_with_hub(
                hub_addr,
                &node_id,
                node_key.as_deref().unwrap_or_default(),
                listen_port,
                advertise.clone(),
            )
            .await
            {
                Ok(token) => {
                    if let Err(err) =
                        persist_node_token_async(config_path.clone(), token.clone()).await
                    {
                        log(&scope, &format!("保存节点 token 失败，本轮不继续上线: {err:#}"));
                        Err(err)
                    } else {
                        if let Ok(mut guard) = token_state.write() {
                            (*guard).clone_from(&token);
                        }
                        refresh_cookie_secret(
                            &scope,
                            cookie_home.as_deref(),
                            config_path.as_deref(),
                            &token,
                        )
                        .await;
                        log(
                            &scope,
                            &format!("hub 已批准加入，已获取节点网络 token（节点 {node_id}）"),
                        );
                        hub_session(
                            hub_addr,
                            &node_id,
                            &token,
                            listen_port,
                            advertise.clone(),
                            allowed_ports.clone(),
                            Arc::clone(&relay_limit),
                        )
                        .await
                    }
                }
                Err(err) => Err(err),
            }
        } else {
            hub_session(
                hub_addr,
                &node_id,
                &current,
                listen_port,
                advertise.clone(),
                allowed_ports.clone(),
                Arc::clone(&relay_limit),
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
                        persist_node_token_async(config_path.clone(), String::new()).await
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

async fn enroll_with_hub(
    hub_addr: SocketAddr,
    node_id: &str,
    node_key: &str,
    listen_port: u16,
    advertise: Option<String>,
) -> Result<String> {
    let mut socket = tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(hub_addr))
        .await
        .context("连接 hub 超时")?
        .with_context(|| format!("连接 hub {hub_addr} 失败"))?;
    write_message(
        &mut socket,
        &NodeMessage::Enroll {
            node_id: node_id.to_string(),
            node_key: node_key.to_string(),
            listen_port,
            advertise,
        },
    )
    .await?;
    let response = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_message(&mut socket))
        .await
        .context("等待 hub 审批结果超时")?
        .context("读取 hub 审批结果失败")?;
    match response {
        Some(NodeMessage::EnrollOk { token, .. }) if !token.trim().is_empty() => Ok(token),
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

async fn hub_session(
    hub_addr: SocketAddr,
    node_id: &str,
    token: &str,
    listen_port: u16,
    advertise: Option<String>,
    allowed_ports: Vec<u16>,
    relay_limit: Arc<Semaphore>,
) -> Result<()> {
    let mut socket = tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(hub_addr))
        .await
        .context("连接 hub 超时")?
        .with_context(|| format!("连接 hub {hub_addr} 失败"))?;
    write_message(
        &mut socket,
        &NodeMessage::Register {
            token: token.to_string(),
            node_id: node_id.to_string(),
            listen_port,
            advertise,
        },
    )
    .await?;
    let response = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_message(&mut socket))
        .await
        .context("等待 hub RegisterOk 超时")?
        .context("读取 hub RegisterOk 失败")?;
    match response {
        Some(NodeMessage::RegisterOk { .. }) => {}
        Some(NodeMessage::Error { code: Some(ErrorCode::InvalidToken), message }) => {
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
                    Some(NodeMessage::RelayRequest { stream_id, target_port }) => {
                        if let Some(permit) = try_acquire_permit(&relay_limit) {
                            let tx = outbound_tx.clone();
                            let token = token.to_string();
                            let node_id = node_id.to_string();
                            let allowed = allowed_ports.clone();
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
                            );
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

fn send_relay_failed(tx: &mpsc::UnboundedSender<NodeMessage>, stream_id: &str, message: String) {
    let _ = tx.send(NodeMessage::RelayFailed { stream_id: stream_id.to_string(), message });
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
        send_relay_failed(&control_tx, stream_id, "target_port 无效".to_string());
        return;
    }
    if !port_allowed(allowed_ports, target_port) {
        send_relay_failed(
            &control_tx,
            stream_id,
            format!("目标端口 {target_port} 不在允许转发列表（[node].allowed_ports）"),
        );
        return;
    }
    let mut target = match connect_local(target_port).await {
        Ok(stream) => stream,
        Err(err) => {
            send_relay_failed(&control_tx, stream_id, err.to_string());
            return;
        }
    };
    let mut hub = match tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(hub_addr))
        .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            send_relay_failed(&control_tx, stream_id, format!("连接 hub {hub_addr} 失败: {err}"));
            return;
        }
        Err(_) => {
            send_relay_failed(&control_tx, stream_id, "连接 hub 超时".to_string());
            return;
        }
    };
    if let Err(err) = write_message(
        &mut hub,
        &NodeMessage::RelayJoin {
            token: token.to_string(),
            stream_id: stream_id.to_string(),
            node_id: node_id.to_string(),
        },
    )
    .await
    {
        send_relay_failed(&control_tx, stream_id, format!("发送 RelayJoin 失败: {err}"));
        return;
    }
    let response = match tokio::time::timeout(HANDSHAKE_TIMEOUT, read_message(&mut hub)).await {
        Ok(Ok(Some(msg))) => msg,
        Ok(Ok(None)) => {
            send_relay_failed(&control_tx, stream_id, "hub 在加入中继后关闭了连接".to_string());
            return;
        }
        Ok(Err(err)) => {
            send_relay_failed(&control_tx, stream_id, format!("读取 RelayJoinOk 失败: {err:#}"));
            return;
        }
        Err(_) => {
            send_relay_failed(&control_tx, stream_id, "等待 RelayJoinOk 超时".to_string());
            return;
        }
    };
    match response {
        NodeMessage::RelayJoinOk { .. } => {}
        NodeMessage::Error { message, .. } => {
            send_relay_failed(&control_tx, stream_id, format!("hub 拒绝中继: {message}"));
            return;
        }
        other => {
            send_relay_failed(&control_tx, stream_id, format!("hub 返回了意外消息: {other:?}"));
            return;
        }
    }
    bridge_or_log(&mut hub, &mut target, &format!("node {node_id} 中继")).await;
}
