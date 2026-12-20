//! hub：接受节点注册、维护在线表、提供 lookup 与中继兜底。

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use abx_core::NodeMessage;
use anyhow::{Context, Result, anyhow};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Semaphore, mpsc, oneshot, watch};

use super::{
    AuthLimiter, HANDSHAKE_TIMEOUT, HEARTBEAT_INTERVAL, HEARTBEAT_TIMEOUT, MAX_CONNECTIONS,
    RELAY_JOIN_TIMEOUT, authenticate, bridge_or_log, connect_local, log, port_allowed,
    random_stream_id, read_message, send_error, shutdown_signal, try_acquire_permit,
    validate_advertise, write_message,
};

struct NodeEntry {
    direct_addr: Option<String>,
    tx: mpsc::UnboundedSender<NodeMessage>,
    conn_id: u64,
}

struct PendingRelay {
    target_node: String,
    tx: oneshot::Sender<Result<TcpStream, String>>,
}

struct HubState {
    hub_id: String,
    token: String,
    self_direct: Option<String>,
    allowed_ports: Vec<u16>,
    nodes: Mutex<HashMap<String, NodeEntry>>,
    pending_relays: Mutex<HashMap<String, PendingRelay>>,
    auth: AuthLimiter,
    conn_limit: Arc<Semaphore>,
    shutdown_tx: watch::Sender<bool>,
    next_conn: AtomicU64,
    next_stream: AtomicU64,
}

impl HubState {
    fn new(
        hub_id: String,
        token: String,
        self_direct: Option<String>,
        allowed_ports: Vec<u16>,
    ) -> Self {
        Self {
            hub_id,
            token,
            self_direct,
            allowed_ports,
            nodes: Mutex::new(HashMap::new()),
            pending_relays: Mutex::new(HashMap::new()),
            auth: AuthLimiter::new(),
            conn_limit: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            shutdown_tx: watch::channel(false).0,
            next_conn: AtomicU64::new(1),
            next_stream: AtomicU64::new(1),
        }
    }

    fn alloc_stream_id(&self) -> String {
        let seq = self.next_stream.fetch_add(1, Ordering::Relaxed);
        random_stream_id(seq)
    }
}

/// 运行 hub（hub 同时也是一个 node；`self_advertise` 用于其他节点直连 hub）。
///
/// `allowed_ports` 是 hub 自身作为目标节点时允许转发的本地端口白名单。
///
/// # Errors
///
/// token 为空、`self_advertise` 非法或监听地址绑定失败时返回错误。
pub async fn run_hub(
    listen: SocketAddr,
    hub_id: String,
    token: String,
    self_advertise: Option<String>,
    allowed_ports: Vec<u16>,
) -> Result<()> {
    if token.trim().is_empty() {
        return Err(anyhow!(
            "节点网络 token 不能为空（配置 [node].token 或环境变量 ABX_NODE_TOKEN）"
        ));
    }
    if let Some(addr) = self_advertise.as_deref().filter(|s| !s.trim().is_empty()) {
        validate_advertise(addr)?;
    }
    let listener =
        TcpListener::bind(listen).await.with_context(|| format!("监听 {listen} 失败"))?;
    let local = listener.local_addr().context("获取监听地址失败")?;
    let scope = format!("hub {hub_id}");
    log(&scope, &format!("监听 {local}；允许转发端口 {allowed_ports:?}"));
    if !local.ip().is_loopback() {
        log(&scope, "提示：监听非回环地址；协议为明文 TCP，请仅在可信局域网 / WireGuard 使用");
    }
    serve_hub(listener, hub_id, token, self_advertise, allowed_ports, shutdown_signal()).await
}

/// 运行 hub 主循环（测试可注入 `shutdown` 与白名单）。
pub(super) async fn serve_hub<F>(
    listener: TcpListener,
    hub_id: String,
    token: String,
    self_direct: Option<String>,
    allowed_ports: Vec<u16>,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    let state = Arc::new(HubState::new(hub_id, token, self_direct, allowed_ports));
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
    // 通知已注册节点断开控制连接，触发客户端重连（进程正常退出/测试优雅关闭时）。
    let _ = state.shutdown_tx.send(true);
    Ok(())
}

async fn handle_hub_connection(state: Arc<HubState>, mut socket: TcpStream, peer: SocketAddr) {
    let first = match tokio::time::timeout(HANDSHAKE_TIMEOUT, read_message(&mut socket)).await {
        Ok(Ok(Some(msg))) => msg,
        Ok(Ok(None)) => return,
        Ok(Err(err)) => {
            log("hub", &format!("{peer} 握手读取失败: {err:#}"));
            return;
        }
        Err(_) => {
            log("hub", &format!("{peer} 握手超时"));
            return;
        }
    };
    match first {
        NodeMessage::Register { token, node_id, listen_port, advertise } => {
            if !authenticate(&state.auth, &state.token, peer.ip(), &token, &mut socket).await {
                return;
            }
            if node_id.trim().is_empty() || listen_port == 0 {
                send_error(&mut socket, "node_id 或 listen_port 无效").await;
                return;
            }
            if let Some(addr) = advertise.as_deref().filter(|s| !s.trim().is_empty()) {
                if let Err(err) = validate_advertise(addr) {
                    send_error(&mut socket, format!("advertise 地址无效: {err}")).await;
                    return;
                }
            }
            handle_register(state, socket, peer, node_id, listen_port, advertise).await;
        }
        NodeMessage::Lookup { token, node_id } => {
            if !authenticate(&state.auth, &state.token, peer.ip(), &token, &mut socket).await {
                return;
            }
            handle_lookup(&state, socket, &node_id).await;
        }
        NodeMessage::RelayOpen { token, target_node, target_port } => {
            if !authenticate(&state.auth, &state.token, peer.ip(), &token, &mut socket).await {
                return;
            }
            handle_relay_open(state, socket, target_node, target_port).await;
        }
        NodeMessage::RelayJoin { token, stream_id, node_id } => {
            if !authenticate(&state.auth, &state.token, peer.ip(), &token, &mut socket).await {
                return;
            }
            handle_relay_join(&state, socket, &stream_id, &node_id).await;
        }
        NodeMessage::Connect { token, target_port } => {
            if !authenticate(&state.auth, &state.token, peer.ip(), &token, &mut socket).await {
                return;
            }
            handle_connect(&state, socket, target_port).await;
        }
        _ => send_error(&mut socket, "不支持的首条消息").await,
    }
}

async fn handle_register(
    state: Arc<HubState>,
    socket: TcpStream,
    peer: SocketAddr,
    node_id: String,
    listen_port: u16,
    advertise: Option<String>,
) {
    let mut shutdown_rx = state.shutdown_tx.subscribe();
    let direct_addr = advertise
        .filter(|s| !s.trim().is_empty())
        .or_else(|| Some(SocketAddr::new(peer.ip(), listen_port).to_string()));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn_id = state.next_conn.fetch_add(1, Ordering::Relaxed);
    let previous = state.nodes.lock().await.insert(
        node_id.clone(),
        NodeEntry { direct_addr: direct_addr.clone(), tx: tx.clone(), conn_id },
    );
    if previous.is_some() {
        log(
            &format!("hub {}", state.hub_id),
            &format!("节点 {node_id} 重复注册，已由新连接顶替旧连接"),
        );
    }
    let (mut reader, mut writer) = socket.into_split();
    if write_message(&mut writer, &NodeMessage::RegisterOk { node_id: node_id.clone() })
        .await
        .is_err()
    {
        remove_node_if_current(&state, &node_id, conn_id).await;
        return;
    }
    let scope = format!("hub {}", state.hub_id);
    log(&scope, &format!("节点上线 {node_id} direct={}", direct_addr.as_deref().unwrap_or("-")));
    let mut last_seen = Instant::now();
    let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;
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
                    Ok(Some(NodeMessage::RelayFailed { stream_id, message })) => {
                        last_seen = Instant::now();
                        let mut pending = state.pending_relays.lock().await;
                        if pending.get(&stream_id).is_some_and(|entry| entry.target_node == node_id) {
                            if let Some(entry) = pending.remove(&stream_id) {
                                let _ = entry.tx.send(Err(message));
                            }
                        }
                    }
                    Ok(Some(NodeMessage::Ping)) => {
                        last_seen = Instant::now();
                        let _ = tx.send(NodeMessage::Pong);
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
            () = wait_shutdown(&mut shutdown_rx) => break,
        }
    }
    let removed = remove_node_if_current(&state, &node_id, conn_id).await;
    if removed {
        fail_pending_for_node(&state, &node_id, "目标节点已离线").await;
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

async fn fail_pending_for_node(state: &HubState, node_id: &str, message: &str) {
    let mut pending = state.pending_relays.lock().await;
    let ids: Vec<String> = pending
        .iter()
        .filter(|(_, entry)| entry.target_node == node_id)
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        if let Some(entry) = pending.remove(&id) {
            let _ = entry.tx.send(Err(message.to_string()));
        }
    }
}

async fn handle_lookup(state: &HubState, mut socket: TcpStream, node_id: &str) {
    let (online, direct_addr) = if node_id == state.hub_id {
        (true, state.self_direct.clone())
    } else {
        let nodes = state.nodes.lock().await;
        match nodes.get(node_id) {
            Some(entry) => (true, entry.direct_addr.clone()),
            None => (false, None),
        }
    };
    let msg = NodeMessage::LookupOk { node_id: node_id.to_string(), online, direct_addr };
    let _ = write_message(&mut socket, &msg).await;
}

async fn handle_relay_open(
    state: Arc<HubState>,
    mut socket: TcpStream,
    target_node: String,
    target_port: u16,
) {
    if target_port == 0 {
        send_error(&mut socket, "target_port 无效").await;
        return;
    }
    if target_node == state.hub_id {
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
        let stream_id = state.alloc_stream_id();
        if write_message(&mut socket, &NodeMessage::RelayOpenOk { stream_id }).await.is_err() {
            return;
        }
        bridge_or_log(&mut socket, &mut target, &format!("hub {}", state.hub_id)).await;
        return;
    }
    let target_tx = {
        let nodes = state.nodes.lock().await;
        nodes.get(&target_node).map(|entry| entry.tx.clone())
    };
    let Some(target_tx) = target_tx else {
        send_error(&mut socket, format!("目标节点不在线: {target_node}")).await;
        return;
    };
    let stream_id = state.alloc_stream_id();
    let (join_tx, join_rx) = oneshot::channel();
    state
        .pending_relays
        .lock()
        .await
        .insert(stream_id.clone(), PendingRelay { target_node: target_node.clone(), tx: join_tx });
    if target_tx
        .send(NodeMessage::RelayRequest { stream_id: stream_id.clone(), target_port })
        .is_err()
    {
        state.pending_relays.lock().await.remove(&stream_id);
        send_error(&mut socket, format!("目标节点控制连接不可用: {target_node}")).await;
        return;
    }
    match tokio::time::timeout(RELAY_JOIN_TIMEOUT, join_rx).await {
        Ok(Ok(Ok(mut target_socket))) => {
            if write_message(&mut socket, &NodeMessage::RelayOpenOk { stream_id }).await.is_err() {
                return;
            }
            bridge_or_log(&mut socket, &mut target_socket, &format!("hub {}", state.hub_id)).await;
        }
        Ok(Ok(Err(message))) => {
            state.pending_relays.lock().await.remove(&stream_id);
            send_error(&mut socket, format!("目标节点中继失败: {message}")).await;
        }
        Ok(Err(_)) => {
            state.pending_relays.lock().await.remove(&stream_id);
            send_error(&mut socket, "目标节点中继连接已取消").await;
        }
        Err(_) => {
            state.pending_relays.lock().await.remove(&stream_id);
            send_error(&mut socket, format!("目标节点中继超时: {target_node}")).await;
        }
    }
}

async fn handle_relay_join(
    state: &HubState,
    mut socket: TcpStream,
    stream_id: &str,
    node_id: &str,
) {
    let outcome = {
        let mut pending = state.pending_relays.lock().await;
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
            send_error(&mut socket, message).await;
            return;
        }
    };
    if write_message(&mut socket, &NodeMessage::RelayJoinOk { stream_id: stream_id.to_string() })
        .await
        .is_err()
    {
        return;
    }
    let _ = join_tx.send(Ok(socket));
}

async fn handle_connect(state: &HubState, mut socket: TcpStream, target_port: u16) {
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
    bridge_or_log(&mut socket, &mut target, &format!("hub {}", state.hub_id)).await;
}
