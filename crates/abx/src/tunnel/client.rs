//! 客户端与本地转发器：`open_tunnel`（直连优先 + hub 中继兜底）、`abx connect`、`abw --node` 临时转发器。

use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use abx_core::NodeMessage;
use anyhow::{Context, Result, anyhow};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

use super::{
    DIRECT_CONNECT_TIMEOUT, HANDSHAKE_TIMEOUT, MAX_CONNECTIONS, RELAY_JOIN_TIMEOUT,
    TCP_CONNECT_TIMEOUT, configure_tcp_keepalive, log, read_reply, resolve_socket_addr,
    try_acquire_permit, write_request,
};

pub(super) async fn lookup_direct(
    hub_addr: SocketAddr,
    token: &str,
    node_id: &str,
) -> Result<Option<String>> {
    let mut socket = tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(hub_addr))
        .await
        .context("连接 hub 超时")?
        .with_context(|| format!("连接 hub {hub_addr} 失败"))?;
    configure_tcp_keepalive(&socket, "connect");
    let req_id = write_request(
        &mut socket,
        &NodeMessage::Lookup { token: token.to_string(), node_id: node_id.to_string() },
    )
    .await?;
    let response = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_reply(&mut socket, &req_id))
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
        Some(NodeMessage::Error { message, .. }) => Err(anyhow!("hub 查询失败: {message}")),
        Some(other) => Err(anyhow!("hub 返回了意外消息: {other:?}")),
        None => Err(anyhow!("hub 关闭了连接")),
    }
}

async fn try_direct(addr: &str, token: &str, target_port: u16) -> Result<TcpStream> {
    let connect = async {
        let mut socket =
            TcpStream::connect(addr).await.with_context(|| format!("直连 {addr} 失败"))?;
        configure_tcp_keepalive(&socket, "connect");
        let req_id = write_request(
            &mut socket,
            &NodeMessage::Connect { token: token.to_string(), target_port },
        )
        .await?;
        let response = read_reply(&mut socket, &req_id).await?.context("直连节点关闭了连接")?;
        match response {
            NodeMessage::ConnectOk => Ok(socket),
            NodeMessage::Error { message, .. } => Err(anyhow!("直连节点拒绝: {message}")),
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
    let mut socket = tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(hub_addr))
        .await
        .context("连接 hub 超时")?
        .with_context(|| format!("连接 hub {hub_addr} 失败"))?;
    configure_tcp_keepalive(&socket, "connect");
    let req_id = write_request(
        &mut socket,
        &NodeMessage::RelayOpen {
            token: token.to_string(),
            target_node: target_node.to_string(),
            target_port,
        },
    )
    .await?;
    let response = tokio::time::timeout(RELAY_JOIN_TIMEOUT, read_reply(&mut socket, &req_id))
        .await
        .context("等待 RelayOpenOk 超时")?
        .context("读取 RelayOpenOk 失败")?;
    match response {
        Some(NodeMessage::RelayOpenOk { .. }) => Ok(socket),
        Some(NodeMessage::Error { message, .. }) => Err(anyhow!("hub 拒绝中继: {message}")),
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

/// 接受本地连接并逐个转发到远端 node 端口（使用共享 token 状态，token 轮换后自动生效）。
///
/// # Errors
///
/// 本地 `accept` 失败或 `once=true` 时转发失败返回错误。
pub(super) async fn serve_local_forwarder_with_token_state(
    listener: TcpListener,
    hub_addr: SocketAddr,
    token_state: Arc<RwLock<String>>,
    target_node: String,
    target_port: u16,
    once: bool,
) -> Result<()> {
    let limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (inbound, peer) = listener.accept().await.context("accept 本地连接失败")?;
        configure_tcp_keepalive(&inbound, "connect");
        let token = token_state.read().map(|v| v.clone()).unwrap_or_default();
        if token.trim().is_empty() {
            let err = anyhow!("节点尚未加入节点网络（无网络 token）");
            if once {
                return Err(err);
            }
            log("connect", &format!("拒绝本地连接 {peer}：{err:#}"));
            continue;
        }
        if once {
            forward_connection(inbound, peer, hub_addr, &token, &target_node, target_port).await?;
            return Ok(());
        }
        let Some(permit) = try_acquire_permit(&limit) else {
            log("connect", &format!("拒绝本地连接 {peer}：并发连接数已达上限"));
            continue;
        };
        let target_node = target_node.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(err) =
                forward_connection(inbound, peer, hub_addr, &token, &target_node, target_port).await
            {
                log("connect", &format!("连接 {peer} 转发失败: {err:#}"));
            }
        });
    }
}

/// 接受本地连接并逐个转发到远端 node 端口。
///
/// `once=true` 时单次转发（含传输中断）失败会返回错误；常驻模式不会因单个连接失败退出。
///
/// # Errors
///
/// 本地 `accept` 失败或 `once=true` 时转发失败返回错误。
pub async fn serve_local_forwarder(
    listener: TcpListener,
    hub_addr: SocketAddr,
    token: String,
    target_node: String,
    target_port: u16,
    once: bool,
) -> Result<()> {
    serve_local_forwarder_with_token_state(
        listener,
        hub_addr,
        Arc::new(RwLock::new(token)),
        target_node,
        target_port,
        once,
    )
    .await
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
    tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await.context("转发中断")?;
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
                // 接收端超时退出并丢弃 rx 时，不进入常驻转发循环。
                if tx.send(Ok(port)).is_err() {
                    return;
                }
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
