//! 节点网络：`abx hub` / `abx node` 的注册、直连、hub 中继与 `abx connect` 本地转发。
//!
//! 控制消息使用单行 JSON（[`NodeMessage`]）；握手完成后同一 TCP 连接直接进入裸字节转发。

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use abx_core::NodeMessage;
use anyhow::{Context, Result, anyhow};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, mpsc, oneshot};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_millis(900);
const RELAY_JOIN_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CONTROL_LINE: usize = 64 * 1024;

/// 解析 `host:port`（支持域名解析）为 `SocketAddr`。
///
/// # Errors
///
/// 地址格式非法、解析失败或没有可用地址时返回错误。
pub async fn resolve_socket_addr(text: &str) -> Result<SocketAddr> {
    let mut addrs =
        tokio::net::lookup_host(text).await.with_context(|| format!("解析地址失败: {text}"))?;
    addrs.next().ok_or_else(|| anyhow!("地址 {text} 没有解析出任何 IP"))
}

/// 读取一行 JSON（逐字节读到换行符，避免 `BufReader` 预读破坏后续裸数据流）。
async fn read_line<R>(reader: &mut R) -> Result<Option<String>>
where
    R: AsyncRead + Unpin,
{
    let mut buf = Vec::with_capacity(128);
    let mut one = [0_u8; 1];
    loop {
        let n = reader.read(&mut one).await.context("读取节点协议失败")?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if one[0] == b'\n' {
            break;
        }
        if one[0] != b'\r' {
            buf.push(one[0]);
        }
        if buf.len() > MAX_CONTROL_LINE {
            return Err(anyhow!("节点协议消息过长"));
        }
    }
    String::from_utf8(buf).map(Some).context("节点协议不是 UTF-8")
}

async fn read_message<R>(reader: &mut R) -> Result<Option<NodeMessage>>
where
    R: AsyncRead + Unpin,
{
    match read_line(reader).await? {
        Some(line) => {
            if line.trim().is_empty() {
                return Ok(None);
            }
            serde_json::from_str(&line)
                .map(Some)
                .with_context(|| format!("解析节点协议消息失败: {line}"))
        }
        None => Ok(None),
    }
}

async fn write_message<W>(writer: &mut W, msg: &NodeMessage) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut line = serde_json::to_string(msg)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

fn token_matches(expected: &str, got: &str) -> bool {
    !expected.is_empty() && expected == got
}

async fn send_error<W>(writer: &mut W, message: impl Into<String>)
where
    W: AsyncWrite + Unpin,
{
    let _ = write_message(writer, &NodeMessage::error(message)).await;
}

fn log(scope: &str, message: &str) {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    eprintln!("[{scope} {secs}] {message}");
}

// ---------------------------------------------------------------------------
// Hub
// ---------------------------------------------------------------------------

struct NodeEntry {
    direct_addr: Option<String>,
    tx: mpsc::UnboundedSender<NodeMessage>,
    conn_id: u64,
}

struct HubState {
    hub_id: String,
    token: String,
    self_direct: Option<String>,
    nodes: Mutex<HashMap<String, NodeEntry>>,
    pending_relays: Mutex<HashMap<String, oneshot::Sender<TcpStream>>>,
    next_conn: AtomicU64,
    next_stream: AtomicU64,
}

impl HubState {
    fn new(hub_id: String, token: String, self_direct: Option<String>) -> Self {
        Self {
            hub_id,
            token,
            self_direct,
            nodes: Mutex::new(HashMap::new()),
            pending_relays: Mutex::new(HashMap::new()),
            next_conn: AtomicU64::new(1),
            next_stream: AtomicU64::new(1),
        }
    }

    fn alloc_stream_id(&self) -> String {
        let seq = self.next_stream.fetch_add(1, Ordering::Relaxed);
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        format!("{ts:x}-{seq}")
    }
}

/// 运行 hub（hub 同时也是一个 node；`self_advertise` 用于其他节点直连 hub）。
///
/// # Errors
///
/// 监听地址绑定失败时返回错误。
pub async fn run_hub(
    listen: SocketAddr,
    hub_id: String,
    token: String,
    self_advertise: Option<String>,
) -> Result<()> {
    if token.trim().is_empty() {
        return Err(anyhow!(
            "节点网络 token 不能为空（配置 [node].token 或环境变量 ABX_NODE_TOKEN）"
        ));
    }
    let listener =
        TcpListener::bind(listen).await.with_context(|| format!("监听 {listen} 失败"))?;
    let local = listener.local_addr().context("获取监听地址失败")?;
    log(&format!("hub {hub_id}"), &format!("监听 {local}"));
    serve_hub(listener, hub_id, token, self_advertise, shutdown_signal()).await
}

async fn serve_hub<F>(
    listener: TcpListener,
    hub_id: String,
    token: String,
    self_advertise: Option<String>,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    let state = Arc::new(HubState::new(hub_id, token, self_advertise));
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
                        let state = Arc::clone(&state);
                        tokio::spawn(async move {
                            handle_hub_connection(state, socket, peer).await;
                        });
                    }
                    Err(err) => log("hub", &format!("accept 失败: {err}")),
                }
            }
        }
    }
    Ok(())
}

async fn handle_hub_connection(state: Arc<HubState>, mut socket: TcpStream, peer: SocketAddr) {
    let Ok(Ok(Some(first))) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, read_message(&mut socket)).await
    else {
        return;
    };
    match first {
        NodeMessage::Register { token, node_id, listen_port, advertise } => {
            if !token_matches(&state.token, &token) {
                send_error(&mut socket, "token 无效").await;
                return;
            }
            if node_id.trim().is_empty() || listen_port == 0 {
                send_error(&mut socket, "node_id 或 listen_port 无效").await;
                return;
            }
            handle_register(state, socket, peer, node_id, listen_port, advertise).await;
        }
        NodeMessage::Lookup { token, node_id } => {
            handle_lookup(&state, socket, &token, &node_id).await;
        }
        NodeMessage::RelayOpen { token, target_node, target_port } => {
            handle_relay_open(state, socket, &token, &target_node, target_port).await;
        }
        NodeMessage::RelayJoin { token, stream_id } => {
            handle_relay_join(&state, socket, &token, &stream_id).await;
        }
        NodeMessage::Connect { token, target_port } => {
            handle_connect(&state, socket, &token, target_port).await;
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
    let direct_addr = advertise
        .filter(|s| !s.trim().is_empty())
        .or_else(|| Some(SocketAddr::new(peer.ip(), listen_port).to_string()));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let conn_id = state.next_conn.fetch_add(1, Ordering::Relaxed);
    state
        .nodes
        .lock()
        .await
        .insert(node_id.clone(), NodeEntry { direct_addr: direct_addr.clone(), tx, conn_id });
    let (mut reader, mut writer) = socket.into_split();
    if write_message(&mut writer, &NodeMessage::RegisterOk { node_id: node_id.clone() })
        .await
        .is_err()
    {
        remove_node_if_current(&state, &node_id, conn_id).await;
        return;
    }
    log(
        &format!("hub {}", state.hub_id),
        &format!("节点上线 {node_id} direct={}", direct_addr.as_deref().unwrap_or("-")),
    );
    loop {
        tokio::select! {
            outbound = rx.recv() => {
                let Some(msg) = outbound else { break };
                if write_message(&mut writer, &msg).await.is_err() {
                    break;
                }
            }
            incoming = read_line(&mut reader) => {
                match incoming {
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
        }
    }
    remove_node_if_current(&state, &node_id, conn_id).await;
    log(&format!("hub {}", state.hub_id), &format!("节点下线 {node_id}"));
}

async fn remove_node_if_current(state: &HubState, node_id: &str, conn_id: u64) {
    let mut nodes = state.nodes.lock().await;
    if nodes.get(node_id).is_some_and(|entry| entry.conn_id == conn_id) {
        nodes.remove(node_id);
    }
}

async fn handle_lookup(state: &HubState, mut socket: TcpStream, token: &str, node_id: &str) {
    if !token_matches(&state.token, token) {
        send_error(&mut socket, "token 无效").await;
        return;
    }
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
    token: &str,
    target_node: &str,
    target_port: u16,
) {
    if !token_matches(&state.token, token) {
        send_error(&mut socket, "token 无效").await;
        return;
    }
    if target_port == 0 {
        send_error(&mut socket, "target_port 无效").await;
        return;
    }
    if target_node == state.hub_id {
        let mut target = match TcpStream::connect(("127.0.0.1", target_port)).await {
            Ok(stream) => stream,
            Err(err) => {
                send_error(&mut socket, format!("hub 连接本地端口 {target_port} 失败: {err}"))
                    .await;
                return;
            }
        };
        let stream_id = state.alloc_stream_id();
        if write_message(&mut socket, &NodeMessage::RelayOpenOk { stream_id }).await.is_err() {
            return;
        }
        let _ = tokio::io::copy_bidirectional(&mut socket, &mut target).await;
        return;
    }
    let target_tx = {
        let nodes = state.nodes.lock().await;
        nodes.get(target_node).map(|entry| entry.tx.clone())
    };
    let Some(target_tx) = target_tx else {
        send_error(&mut socket, format!("目标节点不在线: {target_node}")).await;
        return;
    };
    let stream_id = state.alloc_stream_id();
    let (join_tx, join_rx) = oneshot::channel();
    state.pending_relays.lock().await.insert(stream_id.clone(), join_tx);
    if target_tx
        .send(NodeMessage::RelayRequest { stream_id: stream_id.clone(), target_port })
        .is_err()
    {
        state.pending_relays.lock().await.remove(&stream_id);
        send_error(&mut socket, format!("目标节点控制连接不可用: {target_node}")).await;
        return;
    }
    match tokio::time::timeout(RELAY_JOIN_TIMEOUT, join_rx).await {
        Ok(Ok(mut target_socket)) => {
            if write_message(&mut socket, &NodeMessage::RelayOpenOk { stream_id }).await.is_err() {
                return;
            }
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut target_socket).await;
        }
        Ok(Err(_)) => {
            send_error(&mut socket, "目标节点中继连接已取消").await;
        }
        Err(_) => {
            state.pending_relays.lock().await.remove(&stream_id);
            send_error(&mut socket, format!("目标节点中继超时: {target_node}")).await;
        }
    }
}

async fn handle_relay_join(state: &HubState, mut socket: TcpStream, token: &str, stream_id: &str) {
    if !token_matches(&state.token, token) {
        send_error(&mut socket, "token 无效").await;
        return;
    }
    let Some(join_tx) = state.pending_relays.lock().await.remove(stream_id) else {
        send_error(&mut socket, format!("中继流不存在或已过期: {stream_id}")).await;
        return;
    };
    if write_message(&mut socket, &NodeMessage::RelayJoinOk { stream_id: stream_id.to_string() })
        .await
        .is_err()
    {
        return;
    }
    let _ = join_tx.send(socket);
}

async fn handle_connect(state: &HubState, mut socket: TcpStream, token: &str, target_port: u16) {
    if !token_matches(&state.token, token) {
        send_error(&mut socket, "token 无效").await;
        return;
    }
    if target_port == 0 {
        send_error(&mut socket, "target_port 无效").await;
        return;
    }
    let mut target = match TcpStream::connect(("127.0.0.1", target_port)).await {
        Ok(stream) => stream,
        Err(err) => {
            send_error(&mut socket, format!("连接本地端口 {target_port} 失败: {err}")).await;
            return;
        }
    };
    if write_message(&mut socket, &NodeMessage::ConnectOk).await.is_err() {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut socket, &mut target).await;
}

// ---------------------------------------------------------------------------
// Node
// ---------------------------------------------------------------------------

/// 运行普通 node 守护进程：监听直连请求，并主动连接 hub 注册/保持控制连接。
///
/// # Errors
///
/// token 为空、监听绑定失败等返回错误。
pub async fn run_node(
    listen: SocketAddr,
    node_id: String,
    token: String,
    advertise: Option<String>,
    hub: Option<SocketAddr>,
) -> Result<()> {
    if token.trim().is_empty() {
        return Err(anyhow!(
            "节点网络 token 不能为空（配置 [node].token 或环境变量 ABX_NODE_TOKEN）"
        ));
    }
    if node_id.trim().is_empty() {
        return Err(anyhow!("node_id 不能为空（--id 或配置 [node].id）"));
    }
    let listener =
        TcpListener::bind(listen).await.with_context(|| format!("监听 {listen} 失败"))?;
    let local = listener.local_addr().context("获取监听地址失败")?;
    log(&format!("node {node_id}"), &format!("监听 {local}"));
    let shutdown = shutdown_signal();
    serve_node(listener, node_id, token, advertise, hub, shutdown).await
}

async fn serve_node<F>(
    listener: TcpListener,
    node_id: String,
    token: String,
    advertise: Option<String>,
    hub: Option<SocketAddr>,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()>,
{
    let listen_port = listener.local_addr().context("获取监听地址失败")?.port();
    let accept_token = token.clone();
    let accept_task = tokio::spawn(async move {
        serve_node_listener(listener, accept_token).await;
    });
    let hub_task = hub.map(|hub_addr| {
        let node_id = node_id.clone();
        let advertise = advertise.filter(|s| !s.trim().is_empty());
        tokio::spawn(async move {
            maintain_hub_connection(hub_addr, node_id, token, listen_port, advertise).await;
        })
    });
    tokio::pin!(shutdown);
    shutdown.await;
    accept_task.abort();
    if let Some(task) = hub_task {
        task.abort();
    }
    Ok(())
}

async fn serve_node_listener(listener: TcpListener, token: String) {
    loop {
        match listener.accept().await {
            Ok((socket, peer)) => {
                let token = token.clone();
                tokio::spawn(async move {
                    handle_node_connection(socket, &token, peer).await;
                });
            }
            Err(err) => log("node", &format!("accept 失败: {err}")),
        }
    }
}

async fn handle_node_connection(mut socket: TcpStream, token: &str, _peer: SocketAddr) {
    let Ok(Ok(Some(first))) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, read_message(&mut socket)).await
    else {
        return;
    };
    match first {
        NodeMessage::Connect { token: got, target_port } => {
            if !token_matches(token, &got) {
                send_error(&mut socket, "token 无效").await;
                return;
            }
            if target_port == 0 {
                send_error(&mut socket, "target_port 无效").await;
                return;
            }
            let mut target = match TcpStream::connect(("127.0.0.1", target_port)).await {
                Ok(stream) => stream,
                Err(err) => {
                    send_error(&mut socket, format!("连接本地端口 {target_port} 失败: {err}"))
                        .await;
                    return;
                }
            };
            if write_message(&mut socket, &NodeMessage::ConnectOk).await.is_err() {
                return;
            }
            let _ = tokio::io::copy_bidirectional(&mut socket, &mut target).await;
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
) {
    let scope = format!("node {node_id}");
    loop {
        match hub_session(hub_addr, &node_id, &token, listen_port, advertise.clone()).await {
            Ok(()) => log(&scope, "hub 控制连接已结束，准备重连"),
            Err(err) => log(&scope, &format!("hub 连接失败: {err:#}")),
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn hub_session(
    hub_addr: SocketAddr,
    node_id: &str,
    token: &str,
    listen_port: u16,
    advertise: Option<String>,
) -> Result<()> {
    let mut socket =
        TcpStream::connect(hub_addr).await.with_context(|| format!("连接 hub {hub_addr} 失败"))?;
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
    let (mut reader, _writer) = socket.into_split();
    loop {
        let msg = read_message(&mut reader).await?;
        match msg {
            Some(NodeMessage::RelayRequest { stream_id, target_port }) => {
                let token = token.to_string();
                tokio::spawn(async move {
                    if let Err(err) =
                        handle_relay_request(hub_addr, &token, &stream_id, target_port).await
                    {
                        log("node", &format!("中继请求 {stream_id} 失败: {err:#}"));
                    }
                });
            }
            Some(_) => {}
            None => return Ok(()),
        }
    }
}

async fn handle_relay_request(
    hub_addr: SocketAddr,
    token: &str,
    stream_id: &str,
    target_port: u16,
) -> Result<()> {
    let mut target = TcpStream::connect(("127.0.0.1", target_port))
        .await
        .with_context(|| format!("连接本地端口 {target_port} 失败"))?;
    let mut hub =
        TcpStream::connect(hub_addr).await.with_context(|| format!("连接 hub {hub_addr} 失败"))?;
    write_message(
        &mut hub,
        &NodeMessage::RelayJoin { token: token.to_string(), stream_id: stream_id.to_string() },
    )
    .await?;
    let response = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_message(&mut hub))
        .await
        .context("等待 RelayJoinOk 超时")?
        .context("读取 RelayJoinOk 失败")?;
    match response {
        Some(NodeMessage::RelayJoinOk { .. }) => {}
        Some(NodeMessage::Error { message }) => return Err(anyhow!("hub 拒绝中继: {message}")),
        Some(other) => return Err(anyhow!("hub 返回了意外消息: {other:?}")),
        None => return Err(anyhow!("hub 在加入中继后关闭了连接")),
    }
    let _ = tokio::io::copy_bidirectional(&mut hub, &mut target).await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Client / forwarder
// ---------------------------------------------------------------------------

async fn lookup_direct(hub_addr: SocketAddr, token: &str, node_id: &str) -> Result<Option<String>> {
    let mut socket =
        TcpStream::connect(hub_addr).await.with_context(|| format!("连接 hub {hub_addr} 失败"))?;
    write_message(
        &mut socket,
        &NodeMessage::Lookup { token: token.to_string(), node_id: node_id.to_string() },
    )
    .await?;
    let response = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_message(&mut socket))
        .await
        .context("等待 LookupOk 超时")?
        .context("读取 LookupOk 失败")?;
    match response {
        Some(NodeMessage::LookupOk { online, direct_addr, .. }) => {
            if online {
                Ok(direct_addr)
            } else {
                Err(anyhow!("节点不在线: {node_id}"))
            }
        }
        Some(NodeMessage::Error { message }) => Err(anyhow!("hub 查询失败: {message}")),
        Some(other) => Err(anyhow!("hub 返回了意外消息: {other:?}")),
        None => Err(anyhow!("hub 关闭了连接")),
    }
}

async fn try_direct(addr: &str, token: &str, target_port: u16) -> Result<TcpStream> {
    let connect = async {
        let mut socket =
            TcpStream::connect(addr).await.with_context(|| format!("直连 {addr} 失败"))?;
        write_message(&mut socket, &NodeMessage::Connect { token: token.to_string(), target_port })
            .await?;
        let response = read_message(&mut socket).await?.context("直连节点关闭了连接")?;
        match response {
            NodeMessage::ConnectOk => Ok(socket),
            NodeMessage::Error { message } => Err(anyhow!("直连节点拒绝: {message}")),
            other => Err(anyhow!("直连节点返回意外消息: {other:?}")),
        }
    };
    tokio::time::timeout(DIRECT_CONNECT_TIMEOUT, connect).await.context("直连握手超时")?
}

async fn open_relay(
    hub_addr: SocketAddr,
    token: &str,
    target_node: &str,
    target_port: u16,
) -> Result<TcpStream> {
    let mut socket =
        TcpStream::connect(hub_addr).await.with_context(|| format!("连接 hub {hub_addr} 失败"))?;
    write_message(
        &mut socket,
        &NodeMessage::RelayOpen {
            token: token.to_string(),
            target_node: target_node.to_string(),
            target_port,
        },
    )
    .await?;
    let response = tokio::time::timeout(RELAY_JOIN_TIMEOUT, read_message(&mut socket))
        .await
        .context("等待 RelayOpenOk 超时")?
        .context("读取 RelayOpenOk 失败")?;
    match response {
        Some(NodeMessage::RelayOpenOk { .. }) => Ok(socket),
        Some(NodeMessage::Error { message }) => Err(anyhow!("hub 拒绝中继: {message}")),
        Some(other) => Err(anyhow!("hub 返回了意外消息: {other:?}")),
        None => Err(anyhow!("hub 关闭了中继连接")),
    }
}

/// 经节点网络打开到 `target_node:target_port` 的数据流：先尝试直连，失败后走 hub 中继。
///
/// # Errors
///
/// hub 不可达、目标不在线或连接失败时返回错误。
pub async fn open_tunnel(
    hub_addr: SocketAddr,
    token: &str,
    target_node: &str,
    target_port: u16,
) -> Result<TcpStream> {
    if target_port == 0 {
        return Err(anyhow!("target_port 无效"));
    }
    let direct_addr = lookup_direct(hub_addr, token, target_node).await?;
    if let Some(addr) = direct_addr {
        match try_direct(&addr, token, target_port).await {
            Ok(stream) => {
                log("connect", &format!("直连 {target_node} ({addr}:{target_port})"));
                return Ok(stream);
            }
            Err(err) => {
                log("connect", &format!("直连 {target_node} 失败，改走 hub 中继: {err:#}"));
            }
        }
    } else {
        log("connect", &format!("{target_node} 无直连地址，走 hub 中继"));
    }
    let stream = open_relay(hub_addr, token, target_node, target_port).await?;
    log("connect", &format!("经 hub 中继连接 {target_node}:{target_port}"));
    Ok(stream)
}

/// 接受本地连接并逐个转发到远端 node 端口。
///
/// # Errors
///
/// `once=true` 时单次转发失败会返回错误；常驻模式不会因单个连接失败退出。
pub async fn serve_local_forwarder(
    listener: TcpListener,
    hub_addr: SocketAddr,
    token: String,
    target_node: String,
    target_port: u16,
    once: bool,
) -> Result<()> {
    loop {
        let (inbound, peer) = listener.accept().await.context("accept 本地连接失败")?;
        if once {
            forward_connection(inbound, peer, hub_addr, &token, &target_node, target_port).await?;
            return Ok(());
        }
        let token = token.clone();
        let target_node = target_node.clone();
        tokio::spawn(async move {
            if let Err(err) =
                forward_connection(inbound, peer, hub_addr, &token, &target_node, target_port).await
            {
                log("connect", &format!("连接 {peer} 转发失败: {err:#}"));
            }
        });
    }
}

async fn forward_connection(
    mut inbound: TcpStream,
    _peer: SocketAddr,
    hub_addr: SocketAddr,
    token: &str,
    target_node: &str,
    target_port: u16,
) -> Result<()> {
    let mut outbound = open_tunnel(hub_addr, token, target_node, target_port).await?;
    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
    Ok(())
}

/// 在后台线程启动仅监听 `127.0.0.1:0` 的临时转发器，返回分配到的本地端口（`abw --node` 用）。
///
/// # Errors
///
/// hub 地址非法、绑定失败或线程启动超时时返回错误文本。
pub fn spawn_forwarder_thread(
    hub_addr: String,
    token: String,
    target_node: String,
    target_port: u16,
) -> Result<u16, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("abx-node-forward".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(err) => {
                    let _ = tx.send(Err(format!("初始化异步运行时失败: {err}")));
                    return;
                }
            };
            runtime.block_on(async move {
                let hub_socket = match resolve_socket_addr(&hub_addr).await {
                    Ok(addr) => addr,
                    Err(err) => {
                        let _ = tx.send(Err(format!("无效的 hub 地址 `{hub_addr}`: {err:#}")));
                        return;
                    }
                };
                let listener = match TcpListener::bind(("127.0.0.1", 0)).await {
                    Ok(listener) => listener,
                    Err(err) => {
                        let _ = tx.send(Err(format!("绑定本地临时端口失败: {err}")));
                        return;
                    }
                };
                let port = match listener.local_addr() {
                    Ok(addr) => addr.port(),
                    Err(err) => {
                        let _ = tx.send(Err(format!("获取临时端口失败: {err}")));
                        return;
                    }
                };
                let _ = tx.send(Ok(port));
                if let Err(err) = serve_local_forwarder(
                    listener,
                    hub_socket,
                    token,
                    target_node,
                    target_port,
                    false,
                )
                .await
                {
                    log("abw-forward", &format!("转发器退出: {err:#}"));
                }
            });
        })
        .map_err(|err| format!("启动转发线程失败: {err}"))?;
    rx.recv_timeout(Duration::from_secs(3)).map_err(|_| "等待本地转发器启动超时".to_string())?
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                let _ = sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener as TokioListener;

    async fn echo_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0_u8; 1024];
                    while let Ok(n) = socket.read(&mut buf).await {
                        if n == 0 || socket.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (addr, handle)
    }

    async fn start_hub(id: &str, token: &str) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hub_id = id.to_string();
        let token = token.to_string();
        let handle = tokio::spawn(async move {
            let _ = serve_hub(listener, hub_id, token, None, std::future::pending::<()>()).await;
        });
        (addr, handle)
    }

    async fn start_leaf(
        id: &str,
        token: &str,
        hub: SocketAddr,
        advertise: Option<String>,
    ) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let id = id.to_string();
        let token = token.to_string();
        let handle = tokio::spawn(async move {
            let _ =
                serve_node(listener, id, token, advertise, Some(hub), std::future::pending::<()>())
                    .await;
        });
        (addr, handle)
    }

    fn start_leaf_on_existing_listener(
        listener: TokioListener,
        id: &str,
        token: &str,
        hub: SocketAddr,
        advertise: String,
    ) -> tokio::task::JoinHandle<()> {
        let id = id.to_string();
        let token = token.to_string();
        tokio::spawn(async move {
            let _ = serve_node(
                listener,
                id,
                token,
                Some(advertise),
                Some(hub),
                std::future::pending::<()>(),
            )
            .await;
        })
    }

    #[tokio::test]
    async fn connects_directly_when_advertised_addr_is_reachable() {
        let (echo_addr, echo_task) = echo_server().await;
        let (hub_addr, hub_task) = start_hub("hub", "secret").await;
        let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
        let leaf_addr = listener.local_addr().unwrap();
        let leaf_task = start_leaf_on_existing_listener(
            listener,
            "leaf",
            "secret",
            hub_addr,
            leaf_addr.to_string(),
        );
        tokio::time::sleep(Duration::from_millis(150)).await;

        let mut stream = open_tunnel(hub_addr, "secret", "leaf", echo_addr.port()).await.unwrap();
        stream.write_all(b"hello-direct").await.unwrap();
        let mut buf = [0_u8; 12];
        stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hello-direct");

        leaf_task.abort();
        hub_task.abort();
        echo_task.abort();
        let _ = leaf_addr;
    }

    #[tokio::test]
    async fn falls_back_to_hub_relay_when_direct_unreachable() {
        let (echo_addr, echo_task) = echo_server().await;
        let (hub_addr, hub_task) = start_hub("hub", "secret").await;
        let (leaf_addr, leaf_task) =
            start_leaf("leaf", "secret", hub_addr, Some("127.0.0.1:1".to_string())).await;
        tokio::time::sleep(Duration::from_millis(150)).await;

        let mut stream = open_tunnel(hub_addr, "secret", "leaf", echo_addr.port()).await.unwrap();
        stream.write_all(b"hello-relay").await.unwrap();
        let mut buf = [0_u8; 11];
        stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hello-relay");

        leaf_task.abort();
        hub_task.abort();
        echo_task.abort();
        let _ = leaf_addr;
    }

    #[tokio::test]
    async fn rejects_wrong_token() {
        let (hub_addr, hub_task) = start_hub("hub", "secret").await;
        let err = lookup_direct(hub_addr, "wrong", "hub").await.unwrap_err();
        assert!(format!("{err:#}").contains("token 无效"), "{err:#}");
        hub_task.abort();
    }

    #[tokio::test]
    async fn local_forwarder_once_copies_bytes() {
        let (echo_addr, echo_task) = echo_server().await;
        let (hub_addr, hub_task) = start_hub("hub", "secret").await;
        let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = serve_local_forwarder(
                listener,
                hub_addr,
                "secret".to_string(),
                "hub".to_string(),
                echo_addr.port(),
                true,
            )
            .await;
        });
        let mut client = TcpStream::connect(addr).await.unwrap();
        client.write_all(b"ping").await.unwrap();
        let mut buf = [0_u8; 4];
        client.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");
        drop(client);
        let _ = handle.await;
        hub_task.abort();
        echo_task.abort();
    }
}
