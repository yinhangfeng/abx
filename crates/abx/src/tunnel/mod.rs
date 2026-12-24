//! 节点网络：`abx hub` / `abx node` 的注册、直连、hub 中继与 `abx connect` 本地转发。
//!
//! 控制消息使用单行 JSON（[`abx_core::NodeMessage`]）；握手完成后同一 TCP 连接直接进入裸字节转发。
//! 模块按职责拆分：`hub`（注册/发现/中继）、`node`（直连监听与控制连接维护）、`client`（发起连接与本地转发）。

mod client;
pub mod enroll;
mod hub;
mod node;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use abx_core::config::{COOKIE_SINK_PORT, ChromeAccessMode, Config, NodePeer};
use abx_core::{ErrorCode, GRANT_TTL_SECS, NODE_PROTOCOL_VERSION, NodeEnvelope, NodeMessage};
use anyhow::{Context, Result, anyhow};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub use client::{
    PersistentForwardTarget, PersistentTargetLoader, discover_hub, hub_capabilities,
    list_chrome_nodes, open_tunnel, open_tunnel_with_identity, request_cookie_refresh,
    resolve_node_identity, serve_local_forwarder, serve_local_forwarder_with_identity,
    serve_persistent_local_forwarder, spawn_forwarder_thread, spawn_forwarder_thread_with_identity,
};
pub use hub::run_hub;
pub use node::{NodeHubRuntime, run_node};

/// 控制连接握手超时。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const UPGRADE_HINT: &str =
    "请将 hub 和 node 两端的 abx 升级到同一版本，并重启两端正在运行的 hub/node 服务";
/// 直连总超时（TCP connect + 握手读写）。
const DIRECT_CONNECT_TIMEOUT: Duration = Duration::from_millis(900);
/// 中继等待目标节点加入的总超时。
const RELAY_JOIN_TIMEOUT: Duration = Duration::from_secs(15);
/// 本地 / 回连 TCP connect 超时。
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// 控制行长度上限。
const MAX_CONTROL_LINE: usize = 64 * 1024;
/// 单进程允许的最大并发连接数（hub / node listener / 本地转发器分别计数）。
const MAX_CONNECTIONS: usize = 256;
/// 常驻转发器本地健康探活标记；命中时直接关闭，不建立远端隧道。
pub(crate) const FORWARDER_HEALTH_MARKER: &[u8] = b"ABX-FORWARDER-HEALTH\n";
/// 控制连接心跳间隔。
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
/// 控制连接心跳超时（超过该时间未收到任何消息即断开/重连）。
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(35);
/// hub 重连初始间隔。
const RECONNECT_MIN: Duration = Duration::from_secs(2);
/// hub 重连最大间隔。
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// 鉴权失败限速：窗口内最多失败次数。
const AUTH_MAX_FAILURES: u32 = 10;
/// 鉴权失败计数窗口。
const AUTH_WINDOW: Duration = Duration::from_secs(60);
/// 鉴权失败达到阈值后的封禁时长。
const AUTH_BLOCK: Duration = Duration::from_secs(30);
/// 数据连接 TCP keepalive 空闲时间。
const TCP_KEEPALIVE_IDLE: Duration = Duration::from_secs(30);
/// 数据连接 TCP keepalive 探测间隔。
const TCP_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// 数据连接 TCP keepalive 失败重试次数。
const TCP_KEEPALIVE_RETRIES: u32 = 3;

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

async fn read_envelope<R>(reader: &mut R) -> Result<Option<NodeEnvelope>>
where
    R: AsyncRead + Unpin,
{
    match read_line(reader).await? {
        Some(line) => {
            if line.trim().is_empty() {
                return Ok(None);
            }
            let envelope: NodeEnvelope = serde_json::from_str(&line).map_err(|err| {
                // 未知版本的消息体可能已变更；仅检查版本用于诊断，不接受该帧。
                #[derive(serde::Deserialize)]
                struct Header {
                    version: u64,
                }
                if let Ok(header) = serde_json::from_str::<Header>(&line)
                    && header.version != u64::from(NODE_PROTOCOL_VERSION)
                {
                    return unsupported_version(header.version);
                }
                // serde 错误可能包含对端字段值；只报告位置，避免泄露凭据。
                anyhow!("解析节点协议消息失败（行 {} 列 {}）", err.line(), err.column())
            })?;
            if envelope.version != NODE_PROTOCOL_VERSION {
                return Err(unsupported_version(u64::from(envelope.version)));
            }
            Ok(Some(envelope))
        }
        None => Ok(None),
    }
}

fn unsupported_version(version: u64) -> anyhow::Error {
    anyhow!("不支持的节点协议版本 {version}（当前支持 {NODE_PROTOCOL_VERSION}）；{UPGRADE_HINT}")
}

async fn read_message<R>(reader: &mut R) -> Result<Option<NodeMessage>>
where
    R: AsyncRead + Unpin,
{
    Ok(read_envelope(reader).await?.map(|envelope| envelope.message))
}

async fn write_envelope<W>(writer: &mut W, envelope: &NodeEnvelope) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut line = serde_json::to_string(envelope)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

async fn write_message<W>(writer: &mut W, msg: &NodeMessage) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    write_envelope(writer, &NodeEnvelope::new(msg.clone())).await
}

/// 发送请求并附带新生成的 `req_id`（响应方应原样回显）。
async fn write_request<W>(writer: &mut W, msg: &NodeMessage) -> Result<String>
where
    W: AsyncWrite + Unpin,
{
    let req_id = new_req_id()?;
    let envelope = NodeEnvelope::new(msg.clone()).with_req_id(req_id.clone());
    write_envelope(writer, &envelope).await?;
    Ok(req_id)
}

/// 读取响应并校验 `req_id` 与请求一致。
async fn read_reply<R>(reader: &mut R, expected_req_id: &str) -> Result<Option<NodeMessage>>
where
    R: AsyncRead + Unpin,
{
    let Some(envelope) = read_envelope(reader).await? else {
        return Ok(None);
    };
    match envelope.req_id.as_deref() {
        Some(got) if got == expected_req_id => Ok(Some(envelope.message)),
        Some(_) => Err(anyhow!("节点协议响应 req_id 不匹配，已拒绝该响应")),
        None => Err(anyhow!("节点协议响应缺少 req_id，对端可能仍在运行旧版 abx；{UPGRADE_HINT}")),
    }
}

/// 发送一条回显请求 `req_id` 的响应。
async fn write_reply<W>(writer: &mut W, req_id: Option<&str>, msg: &NodeMessage) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let mut envelope = NodeEnvelope::new(msg.clone());
    envelope.req_id = req_id.map(str::to_string);
    write_envelope(writer, &envelope).await
}

/// 常量时间比较共享 token（先做 SHA-256 再逐字节异或累计，避免长度与时序侧信道）。
fn token_matches(expected: &str, got: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let expected_hash = Sha256::digest(expected.as_bytes());
    let got_hash = Sha256::digest(got.as_bytes());
    let mut diff = 0_u8;
    for (a, b) in expected_hash.iter().zip(got_hash.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// 把字节编码为小写 hex。
fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 用 CSPRNG 生成 16 字节中继流 id（32 位 hex）。
fn random_stream_id() -> Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).context("生成中继流 id 失败")?;
    Ok(hex_encode(&bytes))
}

/// 用 CSPRNG 生成请求关联 id（16 位 hex），用于日志/响应匹配。
fn new_req_id() -> Result<String> {
    let mut bytes = [0_u8; 8];
    getrandom::fill(&mut bytes).context("生成请求 id 失败")?;
    Ok(hex_encode(&bytes))
}

/// 为节点网络 TCP 连接启用 keepalive（失败只记日志，不阻断连接）。
fn configure_tcp_keepalive(stream: &TcpStream, scope: &str) {
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(TCP_KEEPALIVE_IDLE)
        .with_interval(TCP_KEEPALIVE_INTERVAL)
        .with_retries(TCP_KEEPALIVE_RETRIES);
    if let Err(err) = socket2::SockRef::from(stream).set_tcp_keepalive(&keepalive) {
        log(scope, &format!("设置 TCP keepalive 失败: {err}"));
    }
}

/// 校验节点自报的 `advertise` 地址（必须是合法的 `host:port`，端口非 0、无 scheme 等异常字符）。
fn validate_advertise(addr: &str) -> Result<()> {
    let trimmed = addr.trim();
    if !trimmed.contains(':') {
        return Err(anyhow!("advertise 需要 host:port 格式: `{addr}`"));
    }
    let hp = abx_core::parse_host_port(trimmed)
        .map_err(|err| anyhow!("advertise `{addr}` 非法: {err}"))?;
    if hp.port == 0 {
        return Err(anyhow!("advertise 端口不能为 0: `{addr}`"));
    }
    if !hp.host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':')) {
        return Err(anyhow!("advertise 主机部分非法: `{addr}`"));
    }
    Ok(())
}

/// 目标端口是否在允许转发白名单内（永远拒绝端口 0）。
fn port_allowed(allowed: &[u16], port: u16) -> bool {
    port != 0 && allowed.contains(&port)
}

/// 带超时地连接目标机本地端口 `127.0.0.1:target_port`。
async fn connect_local(target_port: u16) -> Result<TcpStream> {
    match tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(("127.0.0.1", target_port)))
        .await
    {
        Ok(Ok(stream)) => {
            configure_tcp_keepalive(&stream, "connect-local");
            Ok(stream)
        }
        Ok(Err(err)) => Err(anyhow!("连接本地端口 {target_port} 失败: {err}")),
        Err(_) => Err(anyhow!("连接本地端口 {target_port} 超时")),
    }
}

/// 双向转发并记录中断错误（半关闭语义由 `copy_bidirectional` 保证）。
async fn bridge_or_log(left: &mut TcpStream, right: &mut TcpStream, scope: &str) {
    if let Err(err) = tokio::io::copy_bidirectional(left, right).await {
        log(scope, &format!("转发中断: {err}"));
    }
}

async fn send_error<W>(writer: &mut W, req_id: Option<&str>, message: impl Into<String>) -> bool
where
    W: AsyncWrite + Unpin,
{
    write_reply(writer, req_id, &NodeMessage::error(message)).await.is_ok()
}

async fn send_error_code<W>(
    writer: &mut W,
    req_id: Option<&str>,
    code: ErrorCode,
    message: impl Into<String>,
) -> bool
where
    W: AsyncWrite + Unpin,
{
    write_reply(writer, req_id, &NodeMessage::error_with_code(code, message)).await.is_ok()
}

async fn send_error_grant_required<W>(
    writer: &mut W,
    req_id: Option<&str>,
    message: impl Into<String>,
) -> bool
where
    W: AsyncWrite + Unpin,
{
    write_reply(writer, req_id, &NodeMessage::error_grant_required(message)).await.is_ok()
}

/// 目标节点的 Chrome / 远程端口访问策略（从配置快照构建）。
#[derive(Debug, Clone)]
pub(crate) struct ChromePolicy {
    pub access: ChromeAccessMode,
    pub peers: Vec<NodePeer>,
    pub chrome_port: u16,
}

impl ChromePolicy {
    pub(crate) fn from_config(config: &Config) -> Self {
        Self {
            access: config.node.chrome_access,
            peers: config.node.peers.clone(),
            chrome_port: config.remote_port_or_default(),
        }
    }

    pub(crate) fn default_allow() -> Self {
        Self { access: ChromeAccessMode::All, peers: Vec::new(), chrome_port: 9222 }
    }

    pub(crate) fn deny_all(chrome_port: u16) -> Self {
        Self { access: ChromeAccessMode::Allowlist, peers: Vec::new(), chrome_port }
    }

    /// 判定 `source_node` 是否可以访问目标端口。
    ///
    /// `hub_name` 是入站访问所属 hub 的稳定 uid（与 peer.hub 匹配）；hub 自身作为目标时传 `None`。
    /// `source_node` 是来源节点的稳定 uid（或旧配置/测试中的节点 id）。
    pub(crate) fn decide(
        &self,
        hub_name: Option<&str>,
        source_node: &str,
        target_port: u16,
        allowed_ports: &[u16],
    ) -> Result<(), String> {
        if !port_allowed(allowed_ports, target_port) {
            return Err(format!("目标端口 {target_port} 不在允许转发列表（[node].allowed_ports）"));
        }
        if target_port == COOKIE_SINK_PORT {
            // cookie sink 由源节点的 send_cookie 决定是否推送；接收端不设来源白名单。
            return Ok(());
        }
        if self.access == ChromeAccessMode::All {
            return Ok(());
        }
        let matched = self.peers.iter().any(|peer| {
            if !peer.enabled || !peer.allow_chrome {
                return false;
            }
            if let Some(hub_uid) = hub_name
                && peer.hub != hub_uid
            {
                return false;
            }
            let target = if !peer.node_uid.trim().is_empty() {
                peer.node_uid.trim()
            } else if peer.node_id.trim() == "hub" {
                hub_name.unwrap_or("hub")
            } else {
                peer.node_id.trim()
            };
            target == source_node || peer.node_id.trim() == source_node
        });
        if matched {
            Ok(())
        } else {
            Err(format!(
                "目标节点未允许节点 `{source_node}` 访问 Chrome（chrome_access=allowlist，且 peers 中未开启 allow_chrome）"
            ))
        }
    }
}

/// 实时读取配置得到的 Chrome 策略与端口白名单。
#[derive(Debug, Clone)]
pub(crate) struct RuntimeAccessPolicy {
    pub policy: ChromePolicy,
    pub allowed_ports: Vec<u16>,
}

/// 实时读取配置文件中的 Chrome 策略与允许转发端口。
///
/// 读取/解析失败时 fail-closed：策略切为不允许任何 peer 的 allowlist，端口白名单清空，
/// 避免启动时为宽松策略的进程在配置损坏后继续放行。
pub(crate) fn current_access_policy(
    config_path: Option<&Path>,
    fallback_policy: &ChromePolicy,
    fallback_ports: &[u16],
) -> RuntimeAccessPolicy {
    let Some(path) = config_path else {
        return RuntimeAccessPolicy {
            policy: fallback_policy.clone(),
            allowed_ports: fallback_ports.to_vec(),
        };
    };
    match std::fs::read_to_string(path) {
        Ok(text) => match Config::parse(&text) {
            Ok(config) => RuntimeAccessPolicy {
                policy: ChromePolicy::from_config(&config),
                allowed_ports: config.allowed_target_ports(),
            },
            Err(err) => {
                log("policy", &format!("解析配置失败，按 fail-closed 拒绝新的访问: {err}"));
                RuntimeAccessPolicy {
                    policy: ChromePolicy::deny_all(fallback_policy.chrome_port),
                    allowed_ports: Vec::new(),
                }
            }
        },
        Err(err) => {
            log("policy", &format!("读取配置失败，按 fail-closed 拒绝新的访问: {err}"));
            RuntimeAccessPolicy {
                policy: ChromePolicy::deny_all(fallback_policy.chrome_port),
                allowed_ports: Vec::new(),
            }
        }
    }
}

/// 一次性 Chrome 访问 grant 的挂起记录。
#[derive(Debug, Clone)]
pub(crate) struct PendingGrant {
    pub hub_name: Option<String>,
    pub source_node: String,
    pub source_key_hash: String,
    pub target_port: u16,
    pub expires_at: Instant,
}

/// 目标节点/ hub 自身维护的一次性 grant 表。
#[derive(Default)]
pub(crate) struct GrantStore {
    inner: std::sync::Mutex<HashMap<String, PendingGrant>>,
}

/// 单节点最多同时挂起的 grant 数量，防止通过 Authorize 请求耗尽内存。
const MAX_PENDING_GRANTS: usize = 1024;

impl GrantStore {
    fn prune_locked(map: &mut HashMap<String, PendingGrant>, now: Instant) {
        map.retain(|_, grant| grant.expires_at > now);
    }

    /// 签发一个绑定 `(hub, source, source_key_hash, port)` 的一次性 grant（16 字节 CSPRNG，30s TTL）。
    pub(crate) fn issue(
        &self,
        hub_name: Option<String>,
        source_node: &str,
        source_key_hash: &str,
        target_port: u16,
    ) -> Result<(String, u64), String> {
        let now = Instant::now();
        let mut map = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::prune_locked(&mut map, now);
        if map.len() >= MAX_PENDING_GRANTS
            && let Some(oldest) =
                map.iter().min_by_key(|(_, entry)| entry.expires_at).map(|(key, _)| key.clone())
        {
            // 固定 TTL 下最早过期即最早签发；满额时淘汰最旧条目，避免被占满阻塞新授权。
            map.remove(&oldest);
        }
        let grant = random_stream_id().map_err(|err| format!("生成 grant 失败: {err:#}"))?;
        map.insert(
            grant.clone(),
            PendingGrant {
                hub_name,
                source_node: source_node.to_string(),
                source_key_hash: source_key_hash.to_string(),
                target_port,
                expires_at: now + Duration::from_secs(GRANT_TTL_SECS),
            },
        );
        Ok((grant, GRANT_TTL_SECS))
    }

    /// 校验并消费 grant；过期、端口/ hub / 来源节点不匹配、来源密钥校验失败或重放均拒绝。
    ///
    /// 校验失败时保留 grant，避免其他节点凭伪造来源烧毁合法来源的 grant。
    pub(crate) fn consume(
        &self,
        grant: &str,
        hub_name: Option<&str>,
        target_port: u16,
        source_node: &str,
        node_key: &str,
    ) -> Result<PendingGrant, String> {
        let now = Instant::now();
        let mut map = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::prune_locked(&mut map, now);
        let Some(entry) = map.get(grant) else {
            return Err("Chrome 访问 grant 无效或已过期，请重新发起连接".to_string());
        };
        if entry.target_port != target_port || entry.hub_name.as_deref() != hub_name {
            return Err("Chrome 访问 grant 与当前目标端口/hub 不匹配".to_string());
        }
        if entry.source_node != source_node {
            return Err("Chrome 访问 grant 与当前来源节点不匹配".to_string());
        }
        let key = node_key.trim();
        let key_ok = !key.is_empty()
            && !entry.source_key_hash.is_empty()
            && token_matches(&entry.source_key_hash, &enroll::key_hash(key));
        if !key_ok {
            return Err("Chrome 访问 grant 来源密钥校验失败".to_string());
        }
        map.remove(grant).ok_or_else(|| "Chrome 访问 grant 已被使用".to_string())
    }
}

pub(crate) fn log(scope: &str, message: &str) {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    eprintln!("[{scope} {secs}] {message}");
}

fn log_listener_start(scope: &str, local: SocketAddr, allowed_ports: &[u16]) {
    let version = env!("CARGO_PKG_VERSION");
    log(
        scope,
        &format!(
            "abx {version}，节点协议 v{NODE_PROTOCOL_VERSION}；监听 {local}；允许转发端口 {allowed_ports:?}"
        ),
    );
}

fn try_acquire_permit(limit: &Arc<Semaphore>) -> Option<OwnedSemaphorePermit> {
    Arc::clone(limit).try_acquire_owned().ok()
}

#[derive(Default)]
struct AuthState {
    count: u32,
    window_start: Option<Instant>,
    blocked_until: Option<Instant>,
}

/// 按来源 IP 的鉴权失败限速器：窗口内失败次数达到阈值后短暂封禁。
struct AuthLimiter {
    entries: std::sync::Mutex<HashMap<IpAddr, AuthState>>,
    max_failures: u32,
    window: Duration,
    block: Duration,
}

impl AuthLimiter {
    fn new() -> Self {
        Self::with_limits(AUTH_MAX_FAILURES, AUTH_WINDOW, AUTH_BLOCK)
    }

    fn with_limits(max_failures: u32, window: Duration, block: Duration) -> Self {
        Self { entries: std::sync::Mutex::new(HashMap::new()), max_failures, window, block }
    }

    fn is_blocked(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(state) = entries.get_mut(&ip) else {
            return false;
        };
        if let Some(until) = state.blocked_until {
            if now < until {
                return true;
            }
            state.blocked_until = None;
            state.count = 0;
            state.window_start = None;
        }
        if state.window_start.is_some_and(|start| now.duration_since(start) > self.window) {
            state.count = 0;
            state.window_start = None;
        }
        false
    }

    fn record_failure(&self, ip: IpAddr) {
        self.record(ip);
    }

    /// 记录一次请求（不区分成败）；用于需要限制总请求速率而非仅失败速率的入口（如 Enroll）。
    fn record_request(&self, ip: IpAddr) {
        self.record(ip);
    }

    fn record(&self, ip: IpAddr) {
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = entries.entry(ip).or_default();
        if state.window_start.is_none_or(|start| now.duration_since(start) > self.window) {
            state.count = 0;
            state.window_start = Some(now);
        }
        state.count = state.count.saturating_add(1);
        if state.count >= self.max_failures {
            state.blocked_until = Some(now + self.block);
        }
        if entries.len() > 1024 {
            entries.retain(|_, entry| {
                entry.blocked_until.is_some_and(|until| until > now)
                    || entry
                        .window_start
                        .is_some_and(|start| now.duration_since(start) <= self.window)
            });
        }
    }

    fn record_success(&self, ip: IpAddr) {
        self.entries.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&ip);
    }
}

async fn authenticate(
    auth: &AuthLimiter,
    expected: &str,
    peer_ip: IpAddr,
    token: &str,
    req_id: Option<&str>,
    socket: &mut TcpStream,
) -> bool {
    authenticate_any(auth, &[expected.to_string()], peer_ip, token, req_id, socket).await
}

/// 校验 token 是否匹配任意一个已配置 hub 的网络 token（多 hub 节点共享监听端口）。
async fn authenticate_any(
    auth: &AuthLimiter,
    expected: &[String],
    peer_ip: IpAddr,
    token: &str,
    req_id: Option<&str>,
    socket: &mut TcpStream,
) -> bool {
    if expected.iter().any(|candidate| token_matches(candidate, token)) {
        auth.record_success(peer_ip);
        true
    } else {
        auth.record_failure(peer_ip);
        let _ = send_error_code(socket, req_id, ErrorCode::InvalidToken, "token 无效").await;
        false
    }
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
mod policy_tests {
    use super::*;
    use abx_core::config::NodePeer;

    fn peer(node_id: &str, allow_chrome: bool) -> NodePeer {
        NodePeer {
            name: format!("peer-{node_id}"),
            hub: "hub".to_string(),
            node_id: node_id.to_string(),
            node_uid: String::new(),
            enabled: true,
            send_cookie: false,
            allow_chrome,
        }
    }

    #[test]
    fn chrome_policy_allows_all_when_port_is_allowed() {
        let policy = ChromePolicy::default_allow();
        assert!(policy.decide(None, "anyone", 9222, &[9222]).is_ok());
        assert!(policy.decide(None, "anyone", 9333, &[9222]).is_err());
    }

    #[test]
    fn chrome_policy_allowlist_matches_enabled_peer_and_exempts_cookie_sink() {
        let mut config = Config::default();
        config.node.chrome_access = ChromeAccessMode::Allowlist;
        config.node.peers.push(peer("source", true));
        config.node.peers.push(NodePeer { enabled: false, ..peer("paused", true) });
        config.node.peers.push(peer("denied", false));
        let policy = ChromePolicy::from_config(&config);
        assert!(policy.decide(Some("hub"), "source", 9222, &[9222, 9998]).is_ok());
        assert!(policy.decide(Some("other"), "source", 9222, &[9222, 9998]).is_err());
        assert!(policy.decide(Some("hub"), "denied", 9222, &[9222, 9998]).is_err());
        assert!(policy.decide(Some("hub"), "paused", 9222, &[9222, 9998]).is_err());
        assert!(policy.decide(Some("hub"), "source", 9333, &[9222]).is_err());
        // cookie sink 不受 allowlist 限制（由发送端 send_cookie 决定）。
        assert!(policy.decide(Some("hub"), "stranger", 9998, &[9998]).is_ok());
    }

    #[test]
    fn grant_store_is_single_use_and_bound_to_hub_source_and_port() {
        let store = GrantStore::default();
        let source_key_hash = enroll::key_hash("source-key");
        let (grant, ttl) =
            store.issue(Some("hub".into()), "source", &source_key_hash, 9222).unwrap();
        assert_eq!(ttl, GRANT_TTL_SECS);
        assert!(store.consume(&grant, Some("other"), 9222, "source", "source-key").is_err());
        assert!(store.consume(&grant, Some("hub"), 9333, "source", "source-key").is_err());
        assert!(store.consume(&grant, Some("hub"), 9222, "other", "source-key").is_err());
        assert!(store.consume(&grant, Some("hub"), 9222, "source", "wrong-key").is_err());
        assert!(store.consume(&grant, Some("hub"), 9222, "source", "").is_err());
        // 校验失败不应烧毁合法来源的 grant。
        let pending = store.consume(&grant, Some("hub"), 9222, "source", "source-key").unwrap();
        assert_eq!(pending.source_node, "source");
        assert_eq!(pending.source_key_hash, source_key_hash);
        assert_eq!(pending.target_port, 9222);
        assert!(store.consume(&grant, Some("hub"), 9222, "source", "source-key").is_err());

        // hub 本机来源同样绑定非空派生密钥摘要，空摘要/空密钥不再被接受。
        let (hub_grant, _) = store.issue(None, "hub", &enroll::key_hash("hub-key"), 9222).unwrap();
        assert!(store.consume(&hub_grant, None, 9222, "hub", "").is_err());
        assert!(store.consume(&hub_grant, None, 9222, "hub", "unexpected-key").is_err());
        let pending = store.consume(&hub_grant, None, 9222, "hub", "hub-key").unwrap();
        assert_eq!(pending.source_node, "hub");
        assert_eq!(pending.source_key_hash, enroll::key_hash("hub-key"));
        let (empty_grant, _) = store.issue(None, "source", "", 9222).unwrap();
        assert!(store.consume(&empty_grant, None, 9222, "source", "source-key").is_err());
    }

    #[test]
    fn grant_store_rejects_expired_and_enforces_pending_limit() {
        let store = GrantStore::default();
        let expired = "a".repeat(32);
        store.inner.lock().unwrap().insert(
            expired.clone(),
            PendingGrant {
                hub_name: None,
                source_node: "source".into(),
                source_key_hash: String::new(),
                target_port: 9222,
                expires_at: Instant::now().checked_sub(Duration::from_secs(1)).unwrap(),
            },
        );
        assert!(store.consume(&expired, None, 9222, "source", "").is_err());

        for index in 0..MAX_PENDING_GRANTS {
            store
                .issue(None, &format!("source-{index}"), &enroll::key_hash("source-key"), 9222)
                .unwrap();
        }
        let overflow_hash = enroll::key_hash("overflow-key");
        let (newest, _) = store.issue(None, "overflow", &overflow_hash, 9222).unwrap();
        assert!(store.inner.lock().unwrap().len() <= MAX_PENDING_GRANTS);
        assert!(store.consume(&newest, None, 9222, "overflow", "overflow-key").is_ok());
    }
}
