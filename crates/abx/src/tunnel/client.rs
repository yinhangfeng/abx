//! 客户端与本地转发器：`open_tunnel`（直连优先 + hub 中继兜底）、`abx connect`、`abw --node` 临时转发器。

use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use abx_core::{ChromeNodeInfo, NodeMessage};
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

/// 对端返回的结构化拒绝错误：携带明确的 `grant_required` 标记（旧对端为 `None`）。
#[derive(Debug)]
struct NodeDenied {
    message: String,
    grant_required: Option<bool>,
}

impl std::fmt::Display for NodeDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NodeDenied {}

/// 错误是否提示需要 Chrome 访问 grant：优先使用协议结构化标记；
/// 仅当对端是未携带该字段的旧版本时，才回退到错误文案兼容匹配。
fn grant_required(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(denied) = cause.downcast_ref::<NodeDenied>() {
            return match denied.grant_required {
                Some(flag) => flag,
                None => denied.message.contains("allowlist") || denied.message.contains("grant"),
            };
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
async fn try_direct(
    addr: &str,
    token: &str,
    source_node: &str,
    node_key: &str,
    target_port: u16,
    grant: Option<&str>,
) -> Result<TcpStream> {
    let connect = async {
        let mut socket =
            TcpStream::connect(addr).await.with_context(|| format!("直连 {addr} 失败"))?;
        configure_tcp_keepalive(&socket, "connect");
        let req_id = write_request(
            &mut socket,
            &NodeMessage::Connect {
                token: token.to_string(),
                source_node: source_node.to_string(),
                node_key: node_key.to_string(),
                target_port,
                grant: grant.map(str::to_string),
            },
        )
        .await?;
        let response = read_reply(&mut socket, &req_id).await?.context("直连节点关闭了连接")?;
        match response {
            NodeMessage::ConnectOk => Ok(socket),
            NodeMessage::Error { message, grant_required, .. } => {
                Err(anyhow::Error::new(NodeDenied {
                    message: format!("直连节点拒绝: {message}"),
                    grant_required,
                }))
            }
            other => Err(anyhow!("直连节点返回意外消息: {other:?}")),
        }
    };
    tokio::time::timeout(DIRECT_CONNECT_TIMEOUT, connect).await.context("直连握手超时")?
}

#[allow(clippy::too_many_arguments)]
async fn open_relay(
    hub_addr: SocketAddr,
    token: &str,
    source_node: &str,
    node_key: &str,
    target_node: &str,
    target_port: u16,
    grant: Option<&str>,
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
            source_node: source_node.to_string(),
            node_key: node_key.to_string(),
            target_node: target_node.to_string(),
            target_port,
            grant: grant.map(str::to_string),
        },
    )
    .await?;
    let response = tokio::time::timeout(RELAY_JOIN_TIMEOUT, read_reply(&mut socket, &req_id))
        .await
        .context("等待 RelayOpenOk 超时")?
        .context("读取 RelayOpenOk 失败")?;
    match response {
        Some(NodeMessage::RelayOpenOk { .. }) => Ok(socket),
        Some(NodeMessage::Error { message, grant_required, .. }) => {
            Err(anyhow::Error::new(NodeDenied {
                message: format!("hub 拒绝中继: {message}"),
                grant_required,
            }))
        }
        Some(other) => Err(anyhow!("hub 返回了意外消息: {other:?}")),
        None => Err(anyhow!("hub 关闭了中继连接")),
    }
}

async fn authorize_grant(
    hub_addr: SocketAddr,
    token: &str,
    source_node: &str,
    node_key: &str,
    target_node: &str,
    target_port: u16,
) -> Result<String> {
    if source_node.trim().is_empty() {
        return Err(anyhow!("缺少发起节点身份（source_node），无法申请 Chrome 访问授权"));
    }
    let mut socket = tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(hub_addr))
        .await
        .context("连接 hub 超时")?
        .with_context(|| format!("连接 hub {hub_addr} 失败"))?;
    configure_tcp_keepalive(&socket, "connect");
    let req_id = write_request(
        &mut socket,
        &NodeMessage::Authorize {
            token: token.to_string(),
            source_node: source_node.to_string(),
            node_key: node_key.to_string(),
            target_node: target_node.to_string(),
            target_port,
        },
    )
    .await?;
    let response = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_reply(&mut socket, &req_id))
        .await
        .context("等待 AuthorizeOk 超时")?
        .context("读取 AuthorizeOk 失败")?;
    match response {
        Some(NodeMessage::AuthorizeOk { grant, .. }) if !grant.trim().is_empty() => Ok(grant),
        Some(NodeMessage::Error { message, .. }) => Err(anyhow!("hub 拒绝授权: {message}")),
        Some(other) => Err(anyhow!("hub 返回了意外消息: {other:?}")),
        None => Err(anyhow!("hub 关闭了授权连接")),
    }
}

/// 经节点网络打开到 `target_node:target_port` 的数据流：先尝试直连，失败后走 hub 中继。
///
/// 旧签名（不携带发起节点身份，适用于 `chrome_access = all` 的目标与 cookie sink）。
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
    open_tunnel_with_identity(hub_addr, token, "", "", target_node, target_port).await
}

/// 携带发起节点身份（`source_node` + 按目标 hub 派生的 `node_key`）打开隧道。
///
/// 直连仍优先；目标启用 `chrome_access = "allowlist"` 拒绝无 grant 的连接时，
/// 自动向 hub 申请一次性 grant 并重试直连 / hub 中继。
///
/// # Errors
///
/// hub 不可达、目标不在线、身份校验失败或访问策略拒绝时返回错误。
#[allow(clippy::too_many_arguments)]
pub async fn open_tunnel_with_identity(
    hub_addr: SocketAddr,
    token: &str,
    source_node: &str,
    node_key: &str,
    target_node: &str,
    target_port: u16,
) -> Result<TcpStream> {
    if target_port == 0 {
        return Err(anyhow!("target_port 无效"));
    }
    let direct_addr = lookup_direct(hub_addr, token, target_node).await?;
    if let Some(addr) = direct_addr.as_deref() {
        match try_direct(addr, token, source_node, node_key, target_port, None).await {
            Ok(stream) => {
                log("connect", &format!("直连 {target_node} ({addr}:{target_port})"));
                return Ok(stream);
            }
            Err(err) if grant_required(&err) => {
                log("connect", &format!("直连 {target_node} 需要授权，向 hub 申请 grant"));
                let issued = authorize_grant(
                    hub_addr,
                    token,
                    source_node,
                    node_key,
                    target_node,
                    target_port,
                )
                .await?;
                match try_direct(addr, token, source_node, node_key, target_port, Some(&issued))
                    .await
                {
                    Ok(stream) => {
                        log("connect", &format!("直连 {target_node} ({addr}:{target_port})"));
                        return Ok(stream);
                    }
                    Err(err) => {
                        // 直连握手可能在目标节点 consume 之后失败（例如回包丢失），该 grant 已作废；
                        // 不再复用，改走中继时按需重新申请。
                        log(
                            "connect",
                            &format!("携 grant 直连 {target_node} 失败，改走 hub 中继: {err:#}"),
                        );
                    }
                }
            }
            Err(err) => {
                log("connect", &format!("直连 {target_node} 失败，改走 hub 中继: {err:#}"));
            }
        }
    } else {
        log("connect", &format!("{target_node} 无直连地址，走 hub 中继"));
    }
    match open_relay(hub_addr, token, source_node, node_key, target_node, target_port, None).await {
        Ok(stream) => {
            log("connect", &format!("经 hub 中继连接 {target_node}:{target_port}"));
            Ok(stream)
        }
        Err(err) if grant_required(&err) => {
            log("connect", &format!("中继 {target_node} 需要授权，向 hub 申请 grant"));
            let issued =
                authorize_grant(hub_addr, token, source_node, node_key, target_node, target_port)
                    .await?;
            let stream = open_relay(
                hub_addr,
                token,
                source_node,
                node_key,
                target_node,
                target_port,
                Some(&issued),
            )
            .await?;
            log("connect", &format!("经 hub 中继连接 {target_node}:{target_port}"));
            Ok(stream)
        }
        Err(err) => Err(err),
    }
}

/// 向 hub 查询当前发起节点可访问的 Chrome 节点列表。
///
/// # Errors
///
/// hub 不可达、身份校验失败或 hub 返回错误时返回错误。
pub async fn list_chrome_nodes(
    hub_addr: SocketAddr,
    token: &str,
    source_node: &str,
    node_key: &str,
) -> Result<Vec<ChromeNodeInfo>> {
    let mut socket = tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(hub_addr))
        .await
        .context("连接 hub 超时")?
        .with_context(|| format!("连接 hub {hub_addr} 失败"))?;
    configure_tcp_keepalive(&socket, "abw-list");
    let req_id = write_request(
        &mut socket,
        &NodeMessage::ListChrome {
            token: token.to_string(),
            source_node: source_node.to_string(),
            node_key: node_key.to_string(),
        },
    )
    .await?;
    let response = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_reply(&mut socket, &req_id))
        .await
        .context("等待 ListChromeOk 超时")?
        .context("读取 ListChromeOk 失败")?;
    match response {
        Some(NodeMessage::ListChromeOk { nodes }) => Ok(nodes),
        Some(NodeMessage::Error { message, .. }) => Err(anyhow!("hub 拒绝查询: {message}")),
        Some(other) => Err(anyhow!("hub 返回了意外消息: {other:?}")),
        None => Err(anyhow!("hub 关闭了连接")),
    }
}

/// 接受本地连接并逐个转发到远端 node 端口（使用共享 token 状态，token 轮换后自动生效）。
///
/// # Errors
///
/// 本地 `accept` 失败或 `once=true` 时转发失败返回错误。
#[allow(clippy::too_many_arguments)]
pub(super) async fn serve_local_forwarder_with_token_state(
    listener: TcpListener,
    hub_addr: SocketAddr,
    token_state: Arc<RwLock<String>>,
    source_node: Option<(String, String)>,
    target_node: String,
    target_port: u16,
    once: bool,
) -> Result<()> {
    let limit = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let identity = source_node.map(|(node, key)| Arc::new((node, key)));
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
            forward_connection(
                inbound,
                peer,
                hub_addr,
                &token,
                identity.as_deref(),
                &target_node,
                target_port,
            )
            .await?;
            return Ok(());
        }
        let Some(permit) = try_acquire_permit(&limit) else {
            log("connect", &format!("拒绝本地连接 {peer}：并发连接数已达上限"));
            continue;
        };
        let target_node = target_node.clone();
        let identity = identity.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(err) = forward_connection(
                inbound,
                peer,
                hub_addr,
                &token,
                identity.as_deref(),
                &target_node,
                target_port,
            )
            .await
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
        None,
        target_node,
        target_port,
        once,
    )
    .await
}

/// 携带发起节点身份的本地转发器（`abx connect` / `abw --node` 使用）。
///
/// # Errors
///
/// 本地 `accept` 失败或 `once=true` 时转发失败返回错误。
#[allow(clippy::too_many_arguments)]
pub async fn serve_local_forwarder_with_identity(
    listener: TcpListener,
    hub_addr: SocketAddr,
    token: String,
    source_node: String,
    node_key: String,
    target_node: String,
    target_port: u16,
    once: bool,
) -> Result<()> {
    serve_local_forwarder_with_token_state(
        listener,
        hub_addr,
        Arc::new(RwLock::new(token)),
        Some((source_node, node_key)),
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
    identity: Option<&(String, String)>,
    target_node: &str,
    target_port: u16,
) -> Result<()> {
    let mut outbound = match identity {
        Some((source_node, node_key)) => {
            open_tunnel_with_identity(
                hub_addr,
                token,
                source_node,
                node_key,
                target_node,
                target_port,
            )
            .await?
        }
        None => open_tunnel(hub_addr, token, target_node, target_port).await?,
    };
    tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await.context("转发中断")?;
    Ok(())
}

/// 在后台线程启动仅监听 `127.0.0.1:0` 的临时转发器，返回分配到的本地端口（`abw --node` 用）。
///
/// 旧签名不带发起节点身份；allowlist 目标应使用 [`spawn_forwarder_thread_with_identity`]。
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
    spawn_forwarder_thread_inner(hub_addr, token, None, target_node, target_port)
}

/// 携带发起节点身份的临时转发器启动入口。
///
/// # Errors
///
/// hub 地址非法、绑定失败或线程启动超时时返回错误文本。
#[allow(clippy::too_many_arguments)]
pub fn spawn_forwarder_thread_with_identity(
    hub_addr: String,
    token: String,
    source_node: String,
    node_key: String,
    target_node: String,
    target_port: u16,
) -> Result<u16, String> {
    spawn_forwarder_thread_inner(
        hub_addr,
        token,
        Some((source_node, node_key)),
        target_node,
        target_port,
    )
}

fn spawn_forwarder_thread_inner(
    hub_addr: String,
    token: String,
    identity: Option<(String, String)>,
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
                if let Err(err) = serve_local_forwarder_with_token_state(
                    listener,
                    hub_socket,
                    Arc::new(RwLock::new(token)),
                    identity,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grant_required_prefers_structured_flag() {
        let structured_false = anyhow::Error::new(NodeDenied {
            message: "目标节点启用 chrome_access=allowlist，缺少 Chrome 访问 grant".to_string(),
            grant_required: Some(false),
        });
        assert!(!grant_required(&structured_false), "结构化标记为 false 时不应按文案误判");

        let structured_true = anyhow::Error::new(NodeDenied {
            message: "其它错误".to_string(),
            grant_required: Some(true),
        });
        assert!(grant_required(&structured_true));

        let wrapped = structured_true.context("外层上下文");
        assert!(grant_required(&wrapped), "应在错误链中识别结构化标记");

        let legacy = anyhow::Error::new(NodeDenied {
            message: "目标节点启用 chrome_access=allowlist，缺少 Chrome 访问 grant".to_string(),
            grant_required: None,
        });
        assert!(grant_required(&legacy), "旧对端缺字段时保留文案回退");

        let legacy_unrelated = anyhow::Error::new(NodeDenied {
            message: "目标端口不在白名单".to_string(),
            grant_required: None,
        });
        assert!(!grant_required(&legacy_unrelated));
        assert!(!grant_required(&anyhow!("普通错误")));
    }
}
