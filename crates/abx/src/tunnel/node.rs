//! node：监听直连请求，并主动连接 hub 维护控制连接（注册 / 中继回连 / 心跳）。

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use abx_core::NodeMessage;
use anyhow::{Context, Result, anyhow};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};

use super::{
    AuthLimiter, HANDSHAKE_TIMEOUT, HEARTBEAT_INTERVAL, HEARTBEAT_TIMEOUT, MAX_CONNECTIONS,
    RECONNECT_MAX, RECONNECT_MIN, TCP_CONNECT_TIMEOUT, authenticate, bridge_or_log, connect_local,
    log, port_allowed, read_message, send_error, shutdown_signal, try_acquire_permit,
    validate_advertise, write_message,
};

struct NodeState {
    token: String,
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
pub async fn run_node(
    listen: SocketAddr,
    node_id: String,
    token: String,
    advertise: Option<String>,
    hub: SocketAddr,
    allowed_ports: Vec<u16>,
) -> Result<()> {
    if token.trim().is_empty() {
        return Err(anyhow!(
            "节点网络 token 不能为空（配置 [node].token 或环境变量 ABX_NODE_TOKEN）"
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
    let shutdown = shutdown_signal();
    serve_node(listener, node_id, token, advertise, hub, allowed_ports, shutdown).await
}

/// 运行 node 主循环（测试可注入 `shutdown`、hub 地址与白名单）。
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
    let listen_port = listener.local_addr().context("获取监听地址失败")?.port();
    let state = Arc::new(NodeState {
        token: token.clone(),
        allowed_ports: allowed_ports.clone(),
        auth: AuthLimiter::new(),
        conn_limit: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
    });
    let accept_task = tokio::spawn(async move {
        serve_node_listener(listener, state).await;
    });
    let relay_limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let hub_task = {
        let advertise = advertise.filter(|s| !s.trim().is_empty());
        tokio::spawn(async move {
            maintain_hub_connection(
                hub,
                node_id,
                token,
                listen_port,
                advertise,
                allowed_ports,
                relay_limit,
            )
            .await;
        })
    };
    tokio::pin!(shutdown);
    shutdown.await;
    accept_task.abort();
    hub_task.abort();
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
            if !authenticate(&state.auth, &state.token, peer.ip(), &token, &mut socket).await {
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

async fn maintain_hub_connection(
    hub_addr: SocketAddr,
    node_id: String,
    token: String,
    listen_port: u16,
    advertise: Option<String>,
    allowed_ports: Vec<u16>,
    relay_limit: Arc<Semaphore>,
) {
    let scope = format!("node {node_id}");
    let mut backoff = RECONNECT_MIN;
    loop {
        let started = Instant::now();
        match hub_session(
            hub_addr,
            &node_id,
            &token,
            listen_port,
            advertise.clone(),
            allowed_ports.clone(),
            Arc::clone(&relay_limit),
        )
        .await
        {
            Ok(()) => log(&scope, "hub 控制连接已结束，准备重连"),
            Err(err) => log(&scope, &format!("hub 连接失败: {err:#}")),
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
        Some(NodeMessage::Error { message }) => return Err(anyhow!("hub 拒绝注册: {message}")),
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
        NodeMessage::Error { message } => {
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
