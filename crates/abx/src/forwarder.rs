//! `abw --cdp node://` 的 session 级常驻本地转发器。
//!
//! 同一 agent-browser session 通过 `--cdp node://` 访问同一目标 Chrome 时，保持同一个
//! `127.0.0.1:<port>` 常驻转发进程和稳定的 `--cdp ws://...` 端点，避免每条命令都
//! 重建 CDP 连接触发 Chrome 144+ 的远程调试授权弹窗。
//!
//! 元数据、启动规格与停止标记都放在 `<cache_dir>/forwarders/` 下（目录 `0700`，
//! 文件 `0600`），不保存 token / `node_key` 等凭据；forwarder 子进程在每条新本地
//! 连接前重新读取配置并走现有隧道鉴权流程。

use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::tunnel::{PersistentForwardTarget, PersistentTargetLoader};

/// `abw` 内部隐藏子命令：启动常驻 session 转发器。
pub const INTERNAL_FORWARDER_CMD: &str = "__forwarder";

const METADATA_VERSION: u32 = 1;
const DEFAULT_IDLE_SECS: u64 = 3600;
const START_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
const FORCE_STOP_TIMEOUT: Duration = Duration::from_secs(2);
const LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const HEALTH_TIMEOUT: Duration = Duration::from_millis(500);

/// 一个常驻 session 转发器的公开元数据（不含任何凭据）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ForwarderMetadata {
    /// 元数据格式版本。
    pub version: u32,
    /// 所属 agent-browser session。
    pub session: String,
    /// 常驻转发器进程 PID。
    pub pid: u32,
    /// 进程启动标识（防 PID 复用；平台相关文本）。
    pub process_start: String,
    /// 本地 loopback 监听端口。
    pub port: u16,
    /// 稳定 hub uid（不是显示名）。
    pub hub_uid: String,
    /// hub 当前显示名快照，用于 uid/名称过渡期的复用判定。
    #[serde(default)]
    pub hub_name: String,
    /// 已解析出的目标节点 uid（旧节点/探测失败时可能为空）。
    pub node_uid: Option<String>,
    /// 用户选择器中的节点 id（用于探测失败时的保守复用）。
    pub node_selector: String,
    /// 传给隧道解析的目标节点（优先 uid）。
    pub target_node: String,
    /// 目标节点上的 Chrome 调试端口。
    pub target_port: u16,
    /// 目标 Chrome 的浏览器级 WebSocket path（旧版为 None）。
    pub chrome_ws_path: Option<String>,
    /// 创建该转发器的 abw 版本；升级后自动替换旧转发器。
    pub abw_version: String,
    /// 创建时间（Unix 秒）。
    pub created_at: u64,
    /// 最近使用时间（Unix 秒）。
    pub last_used_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ForwarderSpec {
    session: String,
    hub_uid: String,
    #[serde(default)]
    hub_name: String,
    node_uid: Option<String>,
    node_selector: String,
    target_node: String,
    target_port: u16,
    chrome_ws_path: Option<String>,
    abw_version: String,
}

/// 父命令查找/创建 session 转发器时的请求。
#[derive(Debug, Clone)]
pub struct ForwarderRequest {
    /// 有效 agent-browser session 名（含默认 session `default`）。
    pub session: String,
    /// 稳定 hub uid。
    pub hub_uid: String,
    /// hub 当前显示名（用于首次连接后 uid 落盘过渡期的复用判定）。
    pub hub_name: String,
    /// 已解析出的目标节点 uid；未解析时为 `None`。
    pub node_uid: Option<String>,
    /// 用户 `--cdp node://` 里的节点 id。
    pub node_selector: String,
    /// 传给隧道解析的目标节点（优先 uid）。
    pub target_node: String,
    /// 目标端口。
    pub target_port: u16,
    /// 目标 Chrome WebSocket path（若节点返回）。
    pub chrome_ws_path: Option<String>,
    /// `ListChrome` 是否成功给出了明确结论；false 时允许保守复用已有转发器。
    pub probe_known: bool,
}

/// 转发器根目录：`<cache_dir>/forwarders`。
#[must_use]
pub fn forwarders_dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join("forwarders")
}

/// session 对应的元数据路径：`<cache_dir>/forwarders/<sha256(session)>.json`。
#[must_use]
pub fn metadata_path(cache_dir: &Path, session: &str) -> PathBuf {
    forwarders_dir(cache_dir).join(format!("{}.json", sha256_hex(session.as_bytes())))
}

fn spec_path(meta_path: &Path) -> PathBuf {
    meta_path.with_extension("spec.json")
}

fn metadata_path_from_spec(spec_path: &Path) -> PathBuf {
    let file_name = spec_path.file_name().and_then(|name| name.to_str());
    if let Some(stem) = file_name.and_then(|name| name.strip_suffix(".spec.json")) {
        spec_path.with_file_name(format!("{stem}.json"))
    } else {
        spec_path.with_extension("json")
    }
}

fn stop_path(meta_path: &Path) -> PathBuf {
    meta_path.with_extension("stop")
}

fn log_path(meta_path: &Path) -> PathBuf {
    meta_path.with_extension("log")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn now_secs() -> u64 {
    u64::try_from(crate::sync::unix_now()).unwrap_or(0)
}

/// 读取 session 元数据（不存在或损坏/不合法时返回 `None`）。
#[must_use]
pub fn read_session_metadata(cache_dir: &Path, session: &str) -> Option<ForwarderMetadata> {
    read_metadata(&metadata_path(cache_dir, session))
}

fn read_metadata(path: &Path) -> Option<ForwarderMetadata> {
    if !fs::symlink_metadata(path).ok()?.file_type().is_file() {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let metadata: ForwarderMetadata = serde_json::from_str(&text).ok()?;
    valid_metadata(&metadata).then_some(metadata)
}

fn valid_metadata(metadata: &ForwarderMetadata) -> bool {
    metadata.version == METADATA_VERSION
        && !metadata.session.is_empty()
        && metadata.pid != 0
        && !metadata.process_start.is_empty()
        && metadata.port != 0
        && !metadata.hub_uid.is_empty()
        && !metadata.target_node.is_empty()
        && metadata.target_port != 0
}

fn write_metadata(path: &Path, metadata: &ForwarderMetadata) -> Result<()> {
    let json = serde_json::to_string_pretty(metadata).context("序列化转发器元数据失败")?;
    crate::sync::write_atomic(path, &format!("{json}\n"))
        .with_context(|| format!("写入转发器元数据失败: {}", path.display()))
}

fn write_spec(path: &Path, spec: &ForwarderSpec) -> Result<()> {
    let json = serde_json::to_string_pretty(spec).context("序列化转发器启动规格失败")?;
    crate::sync::write_atomic(path, &format!("{json}\n"))
        .with_context(|| format!("写入转发器启动规格失败: {}", path.display()))
}

/// 获取指定 PID 的启动标识，用于区分正常存活与 PID 复用。
#[must_use]
pub fn process_start_token(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let stat_text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let close = stat_text.rfind(')')?;
        let rest = stat_text.get(close + 1..)?;
        let mut fields = rest.split_whitespace();
        let state = fields.next()?;
        // 僵尸/死亡进程尚未被父进程回收时仍保留 PID 与 starttime，但已不是可用的转发器。
        if matches!(state, "Z" | "X" | "x") {
            return None;
        }
        // `rest` 从第 3 个字段（state）开始；starttime 是第 22 个字段，即索引 19。
        let start_time = fields.nth(18)?;
        Some(format!("linux:{start_time}"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        process_start_via_ps(pid)
    }
}

#[cfg(not(target_os = "linux"))]
fn process_start_via_ps(pid: u32) -> Option<String> {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "stat=,lstart="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim();
    let split = text.find(char::is_whitespace)?;
    let (state, started_at) = text.split_at(split);
    if state.starts_with('Z') {
        return None;
    }
    let started_at = started_at.trim();
    if started_at.is_empty() { None } else { Some(format!("ps:{started_at}")) }
}

/// PID + 启动标识是否仍对应同一个存活进程。
#[must_use]
pub fn metadata_process_alive(metadata: &ForwarderMetadata) -> bool {
    process_start_token(metadata.pid).as_deref() == Some(metadata.process_start.as_str())
}

fn reuse_compatible(metadata: &ForwarderMetadata, request: &ForwarderRequest) -> bool {
    let same_hub = metadata.hub_uid == request.hub_uid
        || (!metadata.hub_name.is_empty() && metadata.hub_name == request.hub_name)
        || (!metadata.hub_name.is_empty() && metadata.hub_name == request.hub_uid)
        || (!request.hub_name.is_empty() && metadata.hub_uid == request.hub_name);
    if !same_hub || metadata.target_port != request.target_port {
        return false;
    }
    if !request.probe_known {
        // 探测失败时保守复用同 hub/端口/选择器的存活转发器，避免 hub 短暂抖动打断 session。
        return metadata.node_selector == request.node_selector
            || metadata.node_uid.as_deref() == Some(request.node_selector.as_str());
    }
    match (metadata.node_uid.as_deref(), request.node_uid.as_deref()) {
        (Some(existing), Some(incoming)) => existing == incoming,
        (Some(existing), None) => {
            metadata.node_selector == request.node_selector || existing == request.node_selector
        }
        (None, Some(incoming)) => {
            metadata.node_selector == request.node_selector || request.node_selector == incoming
        }
        (None, None) => metadata.node_selector == request.node_selector,
    }
}

fn update_metadata_from_request(metadata: &mut ForwarderMetadata, request: &ForwarderRequest) {
    metadata.last_used_at = now_secs();
    // 稳定 uid 是权威身份：只有元数据仍是旧的名称快照时才接受请求里的 uid，
    // 不能因为旧调用方仍传显示名而把已经落盘的 uid 降级成名称。
    let request_is_legacy_alias =
        !metadata.hub_name.is_empty() && request.hub_uid == metadata.hub_name;
    if request.hub_uid != metadata.hub_uid && !request_is_legacy_alias {
        metadata.hub_uid.clone_from(&request.hub_uid);
    }
    if !request.hub_name.is_empty() {
        metadata.hub_name.clone_from(&request.hub_name);
    }
    if !request.probe_known {
        return;
    }
    metadata.node_selector.clone_from(&request.node_selector);
    if let Some(uid) = &request.node_uid {
        metadata.node_uid = Some(uid.clone());
        metadata.target_node.clone_from(&request.target_node);
    } else if metadata.node_uid.is_none() {
        metadata.target_node.clone_from(&request.target_node);
    }
    if let Some(path) = &request.chrome_ws_path {
        metadata.chrome_ws_path = Some(path.clone());
    }
}

fn cleanup_files(meta_path: &Path) {
    cleanup_control_files(meta_path);
    let _ = fs::remove_file(log_path(meta_path));
}

/// 清理控制文件但保留日志：子进程在返回错误前调用，父进程仍能读到失败原因。
fn cleanup_control_files(meta_path: &Path) {
    let _ = fs::remove_file(meta_path);
    let _ = fs::remove_file(stop_path(meta_path));
    let _ = fs::remove_file(spec_path(meta_path));
}

fn cleanup_owned_files(meta_path: &Path, pid: u32) {
    if read_metadata(meta_path).is_some_and(|current| current.pid == pid) {
        let _ = fs::remove_file(meta_path);
        let _ = fs::remove_file(spec_path(meta_path));
    }
    if stop_matches_pid(&stop_path(meta_path), pid) {
        let _ = fs::remove_file(stop_path(meta_path));
    }
}

fn stop_matches_pid(path: &Path, pid: u32) -> bool {
    if !fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file()) {
        return false;
    }
    fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
        .is_some_and(|value| value == pid)
}

/// 从环境变量解析空闲回收时长；`0` 表示禁用，非法值回退默认 1 小时。
#[must_use]
pub fn idle_timeout_from_env() -> Duration {
    parse_idle_timeout(std::env::var("ABX_FORWARD_IDLE_SECS").ok().as_deref())
}

fn parse_idle_timeout(raw: Option<&str>) -> Duration {
    raw.and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(Duration::from_secs(DEFAULT_IDLE_SECS), Duration::from_secs)
}

/// 每条新隧道连接前重读配置，按稳定 hub uid 解析当前 uplink 与凭据。
///
/// # Errors
///
/// 配置读取/迁移失败、hub 已不在配置中、缺少 token 或 `node_key` 时返回错误。
pub fn load_forward_target(
    hub_uid: &str,
    target_node: &str,
    target_port: u16,
) -> Result<PersistentForwardTarget> {
    let loaded = crate::config::load_for_node_client().context("重读 abx 配置失败")?;
    let uplinks =
        crate::node_client::resolve_uplinks(&loaded.config.node).map_err(anyhow::Error::msg)?;
    // 兼容首次连接后 hub 配置从“本地名”迁移为“稳定 uid”的过渡期：优先按 uid，
    // 找不到时再按显示名匹配；同名多 hub 必须显式消歧，不能静默选一个。
    let mut matches: Vec<_> = uplinks
        .into_iter()
        .filter(|uplink| uplink.uid == hub_uid || uplink.name == hub_uid)
        .collect();
    if matches.len() > 1 {
        return Err(anyhow!("hub `{hub_uid}` 匹配到多个路由，请用稳定 uid 指定"));
    }
    let uplink = matches.pop().ok_or_else(|| anyhow!("配置中已找不到 hub uid/名称 `{hub_uid}`"))?;
    if uplink.token.trim().is_empty() {
        return Err(anyhow!("hub `{}` 缺少网络 token", uplink.name));
    }
    if uplink.node_key.trim().is_empty() {
        return Err(anyhow!("hub `{}` 缺少节点身份密钥", uplink.name));
    }
    Ok(PersistentForwardTarget {
        hub_addr: uplink.address,
        token: uplink.token,
        source_node: uplink.source_node,
        node_key: uplink.node_key,
        target_node: target_node.to_string(),
        target_port,
    })
}

/// 查找并复用、或启动一个新的 session 常驻转发器。
///
/// 整个过程持有 per-session 文件锁，确保并发命令不会创建多个转发器。
///
/// # Errors
///
/// 锁等待超时、旧转发器停止失败、子进程启动或就绪超时时返回错误。
pub fn ensure_forwarder(cache_dir: &Path, request: &ForwarderRequest) -> Result<ForwarderMetadata> {
    let meta_path = metadata_path(cache_dir, &request.session);
    let _guard = crate::lock::acquire_lock_with(&meta_path, "session 转发器", LOCK_WAIT_TIMEOUT)?;
    if let Some(mut metadata) = read_metadata(&meta_path) {
        if metadata_process_alive(&metadata) {
            if metadata.abw_version == env!("CARGO_PKG_VERSION")
                && reuse_compatible(&metadata, request)
                && probe_forwarder_health(metadata.port)
            {
                update_metadata_from_request(&mut metadata, request);
                write_metadata(&meta_path, &metadata)?;
                return Ok(metadata);
            }
            stop_forwarder_locked(&meta_path, &metadata)?;
        } else {
            cleanup_files(&meta_path);
        }
    }

    let spec_path = spec_path(&meta_path);
    let spec = ForwarderSpec {
        session: request.session.clone(),
        hub_uid: request.hub_uid.clone(),
        hub_name: request.hub_name.clone(),
        node_uid: request.node_uid.clone(),
        node_selector: request.node_selector.clone(),
        target_node: request.target_node.clone(),
        target_port: request.target_port,
        chrome_ws_path: request.chrome_ws_path.clone(),
        abw_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    write_spec(&spec_path, &spec)?;
    let log_path = log_path(&meta_path);
    let mut child = match spawn_forwarder_process(&spec_path, &log_path) {
        Ok(child) => child,
        Err(err) => {
            cleanup_files(&meta_path);
            return Err(err);
        }
    };
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if let Some(metadata) = read_metadata(&meta_path)
            && metadata.pid == child.id()
            && metadata_process_alive(&metadata)
            && probe_forwarder_health(metadata.port)
        {
            let _ = fs::remove_file(&spec_path);
            return Ok(metadata);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let detail = fs::read_to_string(&log_path).unwrap_or_default();
                let detail = detail.trim();
                cleanup_files(&meta_path);
                return Err(anyhow!(
                    "启动 session 转发器失败（子进程退出码 {:?}）{}{}",
                    status.code(),
                    if detail.is_empty() { "" } else { ": " },
                    detail
                ));
            }
            Ok(None) => {}
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                cleanup_files(&meta_path);
                return Err(anyhow!("等待 session 转发器启动失败: {err}"));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            cleanup_files(&meta_path);
            return Err(anyhow!("等待 session 转发器启动超时（{}s）", START_TIMEOUT.as_secs()));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn probe_forwarder_health(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, HEALTH_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(HEALTH_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HEALTH_TIMEOUT));
    if stream.write_all(crate::tunnel::FORWARDER_HEALTH_MARKER).is_err() {
        return false;
    }
    let mut byte = [0_u8; 1];
    matches!(stream.read(&mut byte), Ok(0))
}

fn spawn_forwarder_process(spec_path: &Path, log_path: &Path) -> Result<Child> {
    let exe = std::env::current_exe().context("获取 abw 可执行文件路径失败")?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let log = options
        .open(log_path)
        .with_context(|| format!("创建转发器日志失败: {}", log_path.display()))?;
    let mut command = Command::new(exe);
    command
        .arg(INTERNAL_FORWARDER_CMD)
        .arg(spec_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS
        command.creation_flags(0x0000_0200 | 0x0000_0008);
    }
    command.spawn().context("启动 session 转发器子进程失败")
}

/// 停止指定 session 的转发器并清理元数据；无转发器时也清理残留文件。
///
/// # Errors
///
/// 锁等待超时或转发器进程无法停止时返回错误。
pub fn stop_session_forwarder(cache_dir: &Path, session: &str) -> Result<bool> {
    let meta_path = metadata_path(cache_dir, session);
    if !meta_path.exists() && !stop_path(&meta_path).exists() && !spec_path(&meta_path).exists() {
        return Ok(false);
    }
    let _guard = crate::lock::acquire_lock_with(&meta_path, "session 转发器", LOCK_WAIT_TIMEOUT)?;
    let Some(metadata) = read_metadata(&meta_path) else {
        cleanup_files(&meta_path);
        return Ok(false);
    };
    stop_forwarder_locked(&meta_path, &metadata)?;
    Ok(true)
}

/// 停止并清理全部 session 转发器（`close --all` 使用），返回停止的转发器数量。
///
/// # Errors
///
/// 目录读取失败或任一转发器无法停止时返回错误。
pub fn stop_all_forwarders(cache_dir: &Path) -> Result<usize> {
    let dir = forwarders_dir(cache_dir);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => {
            return Err(err).with_context(|| format!("读取转发器目录失败: {}", dir.display()));
        }
    };
    let mut stopped = 0;
    for entry in entries {
        let entry = entry.context("读取转发器目录项失败")?;
        let path = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if path.extension() != Some(std::ffi::OsStr::new("json")) || name.ends_with(".spec.json") {
            continue;
        }
        let _guard = crate::lock::acquire_lock_with(&path, "session 转发器", LOCK_WAIT_TIMEOUT)?;
        if let Some(metadata) = read_metadata(&path) {
            stop_forwarder_locked(&path, &metadata)?;
            stopped += 1;
        } else {
            cleanup_files(&path);
        }
    }
    Ok(stopped)
}

fn stop_forwarder_locked(meta_path: &Path, metadata: &ForwarderMetadata) -> Result<()> {
    if metadata_process_alive(metadata) {
        let stop = stop_path(meta_path);
        crate::sync::write_atomic(&stop, &format!("{}\n", metadata.pid))
            .with_context(|| format!("写入停止标记失败: {}", stop.display()))?;
        if !wait_process_gone(metadata, STOP_TIMEOUT) {
            terminate_process(metadata, false)?;
            if !wait_process_gone(metadata, FORCE_STOP_TIMEOUT) {
                terminate_process(metadata, true)?;
                let _ = wait_process_gone(metadata, FORCE_STOP_TIMEOUT);
            }
        }
        if metadata_process_alive(metadata) {
            return Err(anyhow!("停止 session 转发器失败（pid {}）", metadata.pid));
        }
    }
    cleanup_files(meta_path);
    Ok(())
}

fn wait_process_gone(metadata: &ForwarderMetadata, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !metadata_process_alive(metadata) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(unix)]
fn terminate_process(metadata: &ForwarderMetadata, force: bool) -> Result<()> {
    if !metadata_process_alive(metadata) {
        return Ok(());
    }
    let signal = if force { "-KILL" } else { "-TERM" };
    let pgid = format!("-{}", metadata.pid);
    let program = if Path::new("/bin/kill").exists() { "/bin/kill" } else { "kill" };
    let output = Command::new(program)
        .args([signal, "--", &pgid])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("发送停止信号失败（pid {}）", metadata.pid))?;
    if output.status.success() || !metadata_process_alive(metadata) {
        Ok(())
    } else {
        Err(anyhow!(
            "发送停止信号失败（pid {}，退出码 {:?}）: {}",
            metadata.pid,
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

#[cfg(windows)]
fn terminate_process(metadata: &ForwarderMetadata, force: bool) -> Result<()> {
    if !metadata_process_alive(metadata) {
        return Ok(());
    }
    let mut command = Command::new("taskkill");
    command.args(["/PID", &metadata.pid.to_string(), "/T"]);
    if force {
        command.arg("/F");
    }
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("发送停止信号失败（pid {}）", metadata.pid))?;
    if output.status.success() || !metadata_process_alive(metadata) {
        Ok(())
    } else {
        Err(anyhow!(
            "发送停止信号失败（pid {}，退出码 {:?}）: {}",
            metadata.pid,
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

#[cfg(not(any(unix, windows)))]
fn terminate_process(_metadata: &ForwarderMetadata, _force: bool) -> Result<()> {
    Ok(())
}

/// 内部子进程入口：读取启动规格，绑定 loopback 端口，写元数据并常驻转发。
///
/// # Errors
///
/// 规格读取/解析失败、目标配置无效、绑定端口失败或转发循环异常时返回错误。
#[allow(clippy::too_many_lines)]
pub fn run_forwarder_process(spec_file: &Path) -> Result<()> {
    let spec_text = fs::read_to_string(spec_file)
        .with_context(|| format!("读取转发器启动规格失败: {}", spec_file.display()))?;
    let spec: ForwarderSpec = serde_json::from_str(&spec_text).context("解析转发器启动规格失败")?;
    if spec.session.is_empty()
        || spec.hub_uid.is_empty()
        || spec.target_node.is_empty()
        || spec.target_port == 0
    {
        return Err(anyhow!("转发器启动规格不完整"));
    }
    let meta_path = metadata_path_from_spec(spec_file);
    let stop = stop_path(&meta_path);

    // 启动时先校验配置能解析当前目标；失败则不留下死元数据。
    if let Err(err) = load_forward_target(&spec.hub_uid, &spec.target_node, spec.target_port) {
        cleanup_control_files(&meta_path);
        return Err(err.context("校验转发目标失败"));
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("初始化转发器异步运行时失败")?;
    let outcome = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .context("绑定 127.0.0.1 临时端口失败")?;
        let port = listener.local_addr().context("读取转发器本地端口失败")?.port();
        let pid = std::process::id();
        let process_start =
            process_start_token(pid).ok_or_else(|| anyhow!("无法获取转发器进程启动标识"))?;
        let now = now_secs();
        let metadata = ForwarderMetadata {
            version: METADATA_VERSION,
            session: spec.session.clone(),
            pid,
            process_start,
            port,
            hub_uid: spec.hub_uid.clone(),
            hub_name: spec.hub_name.clone(),
            node_uid: spec.node_uid.clone(),
            node_selector: spec.node_selector.clone(),
            target_node: spec.target_node.clone(),
            target_port: spec.target_port,
            chrome_ws_path: spec.chrome_ws_path.clone(),
            abw_version: spec.abw_version.clone(),
            created_at: now,
            last_used_at: now,
        };
        write_metadata(&meta_path, &metadata)?;
        let _ = fs::remove_file(spec_file);

        let hub_uid = spec.hub_uid.clone();
        let initial_target_node = spec.target_node.clone();
        let target_port = spec.target_port;
        let meta_for_loader = meta_path.clone();
        let loader: PersistentTargetLoader = Arc::new(move || {
            let target_node = read_metadata(&meta_for_loader)
                .filter(|current| current.pid == std::process::id())
                .map_or_else(|| initial_target_node.clone(), |current| current.target_node);
            load_forward_target(&hub_uid, &target_node, target_port)
        });
        let idle_timeout = idle_timeout_from_env();
        if idle_timeout.is_zero() {
            crate::tunnel::log(
                "abw-forward",
                "警告：ABX_FORWARD_IDLE_SECS=0 已禁用空闲回收，转发器将常驻直到 close 或元数据失效",
            );
        }
        let result = crate::tunnel::serve_persistent_local_forwarder(
            listener,
            loader,
            idle_timeout,
            &stop,
            &meta_path,
        )
        .await;
        cleanup_owned_files(&meta_path, pid);
        result
    });
    if outcome.is_err() {
        cleanup_owned_files(&meta_path, std::process::id());
        let _ = fs::remove_file(spec_file);
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_path_is_hashed_per_session() {
        let dir = Path::new("/tmp/abx-cache");
        let a = metadata_path(dir, "s/1");
        let b = metadata_path(dir, "s/2");
        assert_ne!(a, b);
        assert_eq!(a.parent(), Some(forwarders_dir(dir).as_path()));
        assert_eq!(metadata_path(dir, "s/1"), a);
        let name = a.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        assert_eq!(Path::new(name).extension(), Some(std::ffi::OsStr::new("json")));
        assert_eq!(name.len(), 64 + 5);
        assert!(!name.contains('/'));
    }

    #[test]
    fn spec_and_metadata_paths_roundtrip() {
        let meta = Path::new("/tmp/forwarders/abc.json");
        let spec = spec_path(meta);
        assert_eq!(spec, Path::new("/tmp/forwarders/abc.spec.json"));
        assert_eq!(metadata_path_from_spec(&spec), meta);
        assert_eq!(stop_path(meta), Path::new("/tmp/forwarders/abc.stop"));
    }

    #[test]
    fn current_process_has_start_token() {
        let token = process_start_token(std::process::id());
        assert!(token.is_some_and(|value| !value.is_empty()));
        assert!(process_start_token(0).is_none());
    }

    #[test]
    fn idle_timeout_parses_env() {
        assert_eq!(parse_idle_timeout(None), Duration::from_secs(3600));
        assert_eq!(parse_idle_timeout(Some("15")), Duration::from_secs(15));
        assert_eq!(parse_idle_timeout(Some("0")), Duration::ZERO);
        assert_eq!(parse_idle_timeout(Some("bogus")), Duration::from_secs(3600));
    }

    fn sample_metadata() -> ForwarderMetadata {
        ForwarderMetadata {
            version: METADATA_VERSION,
            session: "s".to_string(),
            pid: 1,
            process_start: "start".to_string(),
            port: 12345,
            hub_uid: "uhub".to_string(),
            hub_name: "hub".to_string(),
            node_uid: Some("unode".to_string()),
            node_selector: "mac".to_string(),
            target_node: "unode".to_string(),
            target_port: 9222,
            chrome_ws_path: Some("/devtools/browser/u".to_string()),
            abw_version: env!("CARGO_PKG_VERSION").to_string(),
            created_at: 1,
            last_used_at: 1,
        }
    }

    fn sample_request() -> ForwarderRequest {
        ForwarderRequest {
            session: "s".to_string(),
            hub_uid: "uhub".to_string(),
            hub_name: "hub".to_string(),
            node_uid: Some("unode".to_string()),
            node_selector: "mac".to_string(),
            target_node: "unode".to_string(),
            target_port: 9222,
            chrome_ws_path: Some("/devtools/browser/u".to_string()),
            probe_known: true,
        }
    }

    #[test]
    fn reuse_compatibility_ignores_late_discovery_fields() {
        let metadata = sample_metadata();
        let request = sample_request();
        assert!(reuse_compatible(&metadata, &request));

        let mut changed = request.clone();
        changed.node_uid = Some("uother".to_string());
        assert!(!reuse_compatible(&metadata, &changed));

        // ws_path 迟到解析/Chrome 重新写出路径不重建转发器，只原地更新元数据。
        let mut changed = request.clone();
        changed.chrome_ws_path = Some("/devtools/browser/v".to_string());
        assert!(reuse_compatible(&metadata, &changed));

        let mut changed = request.clone();
        changed.target_port = 9223;
        assert!(!reuse_compatible(&metadata, &changed));

        // ListChrome 失败时：同 hub、端口、选择器可保守复用。
        let mut failed = request.clone();
        failed.probe_known = false;
        failed.node_uid = None;
        failed.target_node = "mac".to_string();
        failed.chrome_ws_path = None;
        assert!(reuse_compatible(&metadata, &failed));

        let mut failed_other = failed.clone();
        failed_other.node_selector = "other".to_string();
        assert!(!reuse_compatible(&metadata, &failed_other));
    }

    #[test]
    fn reuse_accepts_hub_name_uid_transition() {
        // 旧元数据只有本地名（hub uid 尚未落盘），新请求已拿到稳定 uid。
        let mut metadata = sample_metadata();
        metadata.hub_uid = "win11".to_string();
        metadata.hub_name.clear();
        let mut request = sample_request();
        request.hub_uid = "uid-123".to_string();
        request.hub_name = "win11".to_string();
        assert!(reuse_compatible(&metadata, &request));

        // 反向：新元数据已有 uid，旧请求仍用本地名。
        metadata.hub_uid = "uid-123".to_string();
        metadata.hub_name = "win11".to_string();
        request.hub_uid = "win11".to_string();
        assert!(reuse_compatible(&metadata, &request));

        // 旧调用方仍传显示名时，不能把已经落盘的稳定 uid 降级。
        update_metadata_from_request(&mut metadata, &request);
        assert_eq!(metadata.hub_uid, "uid-123");
        assert_eq!(metadata.hub_name, "win11");
    }

    #[test]
    fn update_metadata_upgrades_late_uid_and_ws_path() {
        let mut metadata = sample_metadata();
        metadata.node_uid = None;
        metadata.node_selector = "mac".to_string();
        metadata.target_node = "mac".to_string();
        metadata.chrome_ws_path = None;
        let request = sample_request();
        assert!(reuse_compatible(&metadata, &request));
        update_metadata_from_request(&mut metadata, &request);
        assert_eq!(metadata.node_uid.as_deref(), Some("unode"));
        assert_eq!(metadata.target_node, "unode");
        assert_eq!(metadata.chrome_ws_path.as_deref(), Some("/devtools/browser/u"));

        // 探测失败不覆盖已解析的稳定字段。
        let mut failed = request.clone();
        failed.probe_known = false;
        failed.node_uid = None;
        failed.chrome_ws_path = None;
        failed.target_node = "mac".to_string();
        update_metadata_from_request(&mut metadata, &failed);
        assert_eq!(metadata.node_uid.as_deref(), Some("unode"));
        assert_eq!(metadata.chrome_ws_path.as_deref(), Some("/devtools/browser/u"));
    }

    #[test]
    fn stop_marker_is_bound_to_pid() {
        let dir = tempfile::tempdir().unwrap();
        let stop = dir.path().join("x.stop");
        fs::write(&stop, "123\n").unwrap();
        assert!(stop_matches_pid(&stop, 123));
        assert!(!stop_matches_pid(&stop, 124));
        fs::write(&stop, "").unwrap();
        assert!(!stop_matches_pid(&stop, 123));
    }

    #[test]
    fn metadata_file_is_private_and_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = metadata_path(dir.path(), "s");
        let metadata = sample_metadata();
        write_metadata(&path, &metadata).unwrap();
        assert_eq!(read_metadata(&path), Some(metadata));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            let dir_mode =
                fs::metadata(forwarders_dir(dir.path())).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            assert_eq!(dir_mode, 0o700);
        }
    }
}
