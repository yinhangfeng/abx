//! `abx init` 与 `abx uninstall` 的编排逻辑：生成配置、agentcookie 二进制、服务单元、
//! LaunchAgent、abw 与 skill 安装，以及对应的撤销。

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::agentcookie::{self, CurlDownloader, Downloader};
use crate::config::LoadedConfig;
use crate::skill::{self, SkillInstallOptions};
use crate::system::{CommandOutput, System};
use crate::templates::{
    self, LAUNCH_AGENT_FILE, LAUNCH_AGENT_HUB_FILE, LAUNCH_AGENT_HUB_LABEL, LAUNCH_AGENT_LABEL,
    LAUNCH_AGENT_NODE_FILE, LAUNCH_AGENT_NODE_LABEL, LAUNCH_AGENT_SINK_FILE,
    LAUNCH_AGENT_SINK_LABEL, LAUNCH_AGENT_WATCH_FILE, LAUNCH_AGENT_WATCH_LABEL, MANAGED_MARKER,
    PLIST_MARKER, UNIT_ABX_HUB, UNIT_ABX_NODE, UNIT_ABX_WATCH, UNIT_AGENTCOOKIE_SINK,
};

/// `abx init --as` 支持的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// 节点网络 hub：安装配置与 `abx hub` 常驻服务（同一套 abx，自身也是节点）。
    Hub,
    /// 节点网络普通节点：安装配置与 `abx node` 常驻服务并加入 hub。
    Node,
}

impl Role {
    /// 解析 `--as` 取值。
    ///
    /// # Errors
    ///
    /// 取值不是已知角色时返回错误。
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "hub" => Ok(Self::Hub),
            "node" => Ok(Self::Node),
            other => Err(anyhow!("无效的 --as 角色 `{other}`（可选：hub、node）")),
        }
    }

    /// 角色的稳定字符串。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hub => "hub",
            Self::Node => "node",
        }
    }
}

/// `abx init` 的选项。
#[derive(Debug, Clone, Default)]
pub struct InitOptions {
    /// 显式角色（`None` 默认为 `node`）。
    pub role: Option<String>,
    /// 只打印将要执行的动作。
    pub dry_run: bool,
    /// `hub` / `node` 角色的节点 id。
    pub node_id: Option<String>,
    /// `hub` / `node` 角色的监听地址。
    pub listen: Option<String>,
    /// `hub` / `node` 角色的直连公告地址。
    pub advertise: Option<String>,
    /// 覆盖自动选择的 cookie 同步角色：`source` / `sink` / `off`。
    pub cookie_sync: Option<String>,
}

/// `abx init` / `abx uninstall` 的摘要（`--json` 输出）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitSummary {
    /// 角色（uninstall 时为 `"uninstall"`）。
    pub role: String,
    /// 是否 dry-run。
    pub dry_run: bool,
    /// 已执行 / 将执行的动作列表。
    pub actions: Vec<String>,
    /// 警告与手工步骤提示。
    pub warnings: Vec<String>,
    /// 是否边执行边输出（CLI 的 `init` 使用；摘要仍会完整收集）。
    #[serde(skip)]
    live: bool,
}

impl InitSummary {
    fn action(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if self.live {
            use std::io::Write as _;
            let prefix = if self.dry_run { "[dry-run] " } else { "" };
            println!("{prefix}{msg}");
            let _ = std::io::stdout().flush();
        }
        self.actions.push(msg);
    }

    fn warn(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        if self.live {
            let prefix = if self.dry_run { "[dry-run] " } else { "" };
            eprintln!("{prefix}警告: {msg}");
        }
        self.warnings.push(msg);
    }
}

fn std_env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

/// 执行 `abx init`（真实环境：系统 `curl` 下载器 + 进程环境）。
///
/// 动作与警告在执行过程中实时输出到 stdout/stderr，同时完整收集到返回的摘要。
///
/// # Errors
///
/// 角色非法、agentcookie 下载/校验失败或读写配置/单元文件失败时返回错误。
pub fn run_init(
    loaded: &LoadedConfig,
    opts: &InitOptions,
    sys: &dyn System,
) -> Result<InitSummary> {
    run_init_impl(loaded, opts, sys, &CurlDownloader, &std_env, true)
}

/// 可注入下载器与环境变量的 `abx init`（测试用，不实时输出）。
///
/// # Errors
///
/// 同 [`run_init`]。
pub fn run_init_with(
    loaded: &LoadedConfig,
    opts: &InitOptions,
    sys: &dyn System,
    downloader: &dyn Downloader,
    get_env: &dyn Fn(&str) -> Option<String>,
) -> Result<InitSummary> {
    run_init_impl(loaded, opts, sys, downloader, get_env, false)
}

fn run_init_impl(
    loaded: &LoadedConfig,
    opts: &InitOptions,
    sys: &dyn System,
    downloader: &dyn Downloader,
    get_env: &dyn Fn(&str) -> Option<String>,
    live: bool,
) -> Result<InitSummary> {
    let role = match &opts.role {
        Some(raw) => Role::parse(raw)?,
        None => Role::Node,
    };
    let mut summary = InitSummary {
        role: role.as_str().to_string(),
        dry_run: opts.dry_run,
        actions: Vec::new(),
        warnings: Vec::new(),
        live,
    };
    let dry_run = opts.dry_run;
    let home = loaded.paths.home.as_path();

    // 1) 默认配置（仅在不存在时写入，不覆盖用户修改）
    ensure_default_config(loaded, sys, dry_run, &mut summary)?;

    // 2) 节点网络 + cookie 同步：hub / node 一体化安装
    init_node_network(
        loaded,
        opts,
        role == Role::Hub,
        sys,
        downloader,
        get_env,
        dry_run,
        home,
        &mut summary,
    )?;
    Ok(summary)
}

fn default_node_id(sys: &dyn System, is_hub: bool) -> String {
    let raw = sys.hostname().unwrap_or_default();
    let mut sanitized = String::new();
    let mut last_replaced = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            sanitized.push(ch);
            last_replaced = false;
        } else if !last_replaced {
            sanitized.push('-');
            last_replaced = true;
        }
    }
    let trimmed = sanitized.trim_matches(['-', '.']);
    let fallback = if is_hub { "hub" } else { "node" };
    let candidate = if trimmed.is_empty() { fallback } else { trimmed };
    let limited = if candidate.len() > 63 {
        candidate.get(..63).unwrap_or(candidate).trim_end_matches(['-', '.'])
    } else {
        candidate
    };
    if limited.is_empty() { fallback.to_string() } else { limited.to_string() }
}

fn generate_node_token() -> Result<String> {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| anyhow!("生成随机 token 失败: {err}"))?;
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut token, "{byte:02x}");
    }
    Ok(token)
}

fn resolve_node_id(
    opts: &InitOptions,
    current: &abx_core::config::NodeConfig,
    is_hub: bool,
    sys: &dyn System,
    summary: &mut InitSummary,
) -> String {
    if let Some(id) =
        opts.node_id.clone().or_else(|| current.id.clone()).filter(|v| !v.trim().is_empty())
    {
        return id;
    }
    let id = default_node_id(sys, is_hub);
    summary.action(format!("未指定 --id，使用主机名作为节点 id: {id}"));
    id
}

fn resolve_node_token(
    current: &abx_core::config::NodeConfig,
    is_hub: bool,
    dry_run: bool,
    summary: &mut InitSummary,
) -> Result<String> {
    if !is_hub {
        if current.network_token.trim().is_empty() && !dry_run {
            summary.action("node 使用 node_key 自动向 hub 申请加入，无需手工提供 token");
        }
        return Ok(current.network_token.clone());
    }
    if let Some(token) = Some(current.network_token.clone()).filter(|v| !v.trim().is_empty()) {
        return Ok(token);
    }
    if dry_run {
        summary.action("hub 将自动生成 32 字节随机网络 token");
        return Ok(String::new());
    }
    let token = generate_node_token()?;
    summary.action("已自动生成节点网络 token（仅保存在本机 0600 配置，不需要分发）");
    Ok(token)
}

fn resolve_node_key(
    current: &abx_core::config::NodeConfig,
    dry_run: bool,
    summary: &mut InitSummary,
) -> Result<Option<String>> {
    if let Some(key) = current.node_key.clone().filter(|v| !v.trim().is_empty()) {
        return Ok(Some(key));
    }
    if dry_run {
        summary.action("将自动生成节点身份根密钥 node_key（用于入网与访问其他节点）");
        return Ok(None);
    }
    let key = generate_node_token()?;
    summary.action("已自动生成节点身份根密钥 node_key（用于入网与访问其他节点）");
    Ok(Some(key))
}

fn resolve_node_listen(
    opts: &InitOptions,
    current: &abx_core::config::NodeConfig,
    is_hub: bool,
) -> String {
    if let Some(listen) = opts.listen.clone().filter(|v| !v.trim().is_empty()) {
        listen
    } else if !current.listen.trim().is_empty()
        && current.listen != abx_core::config::DEFAULT_NODE_LISTEN
    {
        current.listen.clone()
    } else if is_hub {
        abx_core::config::DEFAULT_HUB_LISTEN.to_string()
    } else {
        abx_core::config::DEFAULT_NODE_LISTEN.to_string()
    }
}

fn node_join_hint(node_cfg: &abx_core::config::NodeConfig) -> String {
    let listen_hp = abx_core::parse_host_port(&node_cfg.listen);
    if let Some(addr) = node_cfg.advertise.as_deref().filter(|v| !v.trim().is_empty()) {
        return addr.to_string();
    }
    match listen_hp {
        Ok(hp) if matches!(hp.host.as_str(), "0.0.0.0" | "::") => {
            format!("<本机IP>:{}", hp.port)
        }
        Ok(hp) => hp.to_string(),
        Err(_) => node_cfg.listen.clone(),
    }
}

fn resolve_cookie_mode(
    opts: &InitOptions,
    is_hub: bool,
    sys: &dyn System,
) -> Result<abx_core::config::CookieSyncMode> {
    if let Some(raw) = &opts.cookie_sync {
        return abx_core::config::CookieSyncMode::parse(raw).map_err(|e| anyhow!(e));
    }
    if is_hub || !sys.is_macos() {
        Ok(abx_core::config::CookieSyncMode::Sink)
    } else {
        Ok(abx_core::config::CookieSyncMode::Source)
    }
}

#[allow(clippy::too_many_arguments)]
fn init_node_network(
    loaded: &LoadedConfig,
    opts: &InitOptions,
    is_hub: bool,
    sys: &dyn System,
    downloader: &dyn Downloader,
    get_env: &dyn Fn(&str) -> Option<String>,
    dry_run: bool,
    home: &Path,
    summary: &mut InitSummary,
) -> Result<()> {
    let current = &loaded.config.node;
    let node_cfg = build_node_config(current, opts, is_hub, sys, dry_run, summary)?;
    let cookie_sync = node_cfg.cookie_sync;
    summary.action(format!(
        "节点 {} 配置: id={}, listen={}",
        if is_hub { "hub" } else { "node" },
        node_cfg.id.as_deref().unwrap_or_default().trim(),
        node_cfg.listen
    ));
    match cookie_sync {
        abx_core::config::CookieSyncMode::Source => {
            let enabled = node_cfg
                .peers
                .iter()
                .filter(|peer| peer.enabled && peer.send_cookie)
                .count();
            if enabled == 0 {
                summary.action(
                    "cookie 同步: source（尚未启用任何发送目标；先用 abx node peer list 确认目标 hub 的 peer 名称，再执行 abx node peer set <peer 名称> --send-cookie on 显式授权；对其他节点使用 abx node peer add <名称> <hub>/<node-id> --send-cookie on）",
                );
            } else {
                summary.action(format!(
                    "cookie 同步: source（abx node 使用本机 agentcookie export 推送到 {enabled} 个目标节点）"
                ));
            }
        }
        abx_core::config::CookieSyncMode::Sink => summary.action(format!(
            "cookie 同步: sink（abx 守护进程监听 127.0.0.1:{}，按 source 保存 sidecar，首个 source 为默认）",
            abx_core::config::COOKIE_SINK_PORT
        )),
        abx_core::config::CookieSyncMode::Off => summary.action("cookie 同步: off"),
    }

    // 1) 更新 config.toml 的 [node] 节（保留其他配置与注释）
    let config_path = &loaded.paths.config_path;
    let existing = sys.read_to_string(config_path)?.unwrap_or_default();
    let base = if existing.trim().is_empty() {
        templates::default_config_toml()
    } else {
        existing.clone()
    };
    let merged = templates::merge_node_config(&base, &node_cfg);
    // 校验合并后的配置仍可解析
    abx_core::config::Config::parse(&merged)
        .map_err(|err| anyhow!("合并 [node] 配置后解析失败：{err}"))?;
    if existing.trim().is_empty() || merged != existing {
        summary.action(format!("更新节点配置 [node]: {}", config_path.display()));
        if !dry_run {
            sys.write_file(config_path, &merged, 0o600)?;
        }
    } else {
        summary.action(format!("节点配置 [node] 已是最新: {}", config_path.display()));
    }

    if !is_hub && node_cfg.hubs.is_empty() {
        summary.action(
            "尚未配置 hub；执行 abx node hub add <name> <host:port> 即可连接（可重复添加多个 hub）",
        );
    }

    // 2) 安装常驻服务：节点网络 daemon
    install_node_service(is_hub, sys, dry_run, home, summary)?;

    // 3) 清理旧版 agentcookie source/sink 服务（原生同步由 abx 节点守护进程完成）
    cleanup_obsolete_cookie_services(sys, dry_run, home, &node_cfg, summary)?;

    // 4) cookie 同步：source 只保留本机 agentcookie 读取器；sink 安装 abx-watch
    match cookie_sync {
        abx_core::config::CookieSyncMode::Off => {}
        abx_core::config::CookieSyncMode::Source => {
            let _agentcookie =
                ensure_agentcookie(loaded, sys, downloader, get_env, dry_run, summary)?;
            ensure_agentcookie_blocklist(sys, dry_run, home, summary)?;
            let enabled =
                node_cfg.peers.iter().filter(|peer| peer.enabled && peer.send_cookie).count();
            summary.action(format!(
                "agentcookie 仅用于本机 Chrome 读取（agentcookie export）；cookie 推送由 abx node 守护进程完成（启用目标 {enabled} 个）"
            ));
        }
        abx_core::config::CookieSyncMode::Sink => {
            install_watch_service(sys, dry_run, home, summary)?;
            summary.action(
                "cookie sink 由运行中的 abx node/hub 在 127.0.0.1:9998 提供，不再安装 agentcookie-sink 服务",
            );
        }
    }

    // 4) abw 与 skill
    install_abw_and_skill(loaded, home, sys, dry_run, summary)?;
    if is_hub {
        summary.action(format!(
            "其他节点加入: 在节点执行 abx init（默认即 node），再执行 abx node hub add <名称> {}（随后在本机执行 abx hub approve <节点id>）",
            node_join_hint(&node_cfg)
        ));
    }
    summary.warn(
        "如需用 abw --remote 连接本机 Chrome，请先在 Chrome 打开 chrome://inspect/#remote-debugging 并开启「Allow remote debugging」",
    );
    Ok(())
}

fn build_node_config(
    current: &abx_core::config::NodeConfig,
    opts: &InitOptions,
    is_hub: bool,
    sys: &dyn System,
    dry_run: bool,
    summary: &mut InitSummary,
) -> Result<abx_core::config::NodeConfig> {
    let id = resolve_node_id(opts, current, is_hub, sys, summary);
    let token = resolve_node_token(current, is_hub, dry_run, summary)?;
    let node_key = resolve_node_key(current, dry_run, summary)?;
    let listen = resolve_node_listen(opts, current, is_hub);
    abx_core::parse_host_port(&listen)
        .map_err(|err| anyhow!("无效的 --listen 地址 `{listen}`：{err}"))?;
    let advertise = opts.advertise.clone().or_else(|| current.advertise.clone());
    if let Some(addr) = advertise.as_deref().filter(|v| !v.trim().is_empty()) {
        abx_core::parse_host_port(addr)
            .map_err(|err| anyhow!("无效的 --advertise 地址 `{addr}`：{err}"))?;
    }
    let cookie_sync = resolve_cookie_mode(opts, is_hub, sys)?;
    if cookie_sync == abx_core::config::CookieSyncMode::Source && !sys.is_macos() {
        return Err(anyhow!("cookie source 仅支持 macOS（Google Chrome 所在机器）"));
    }
    for peer in &current.peers {
        templates::validate_peer_name(&peer.name).map_err(|err| anyhow!(err))?;
        crate::tunnel::enroll::validate_node_id(&peer.node_id)?;
    }
    let hubs = if is_hub { Vec::new() } else { current.hubs.clone() };
    let peers = current.peers.clone();
    let uid = current
        .resolved_uid()
        .or_else(|| node_key.as_deref().map(abx_core::config::node_uid_from_key));
    Ok(abx_core::config::NodeConfig {
        role: Some(if is_hub {
            abx_core::config::NodeRole::Hub
        } else {
            abx_core::config::NodeRole::Node
        }),
        id: Some(id.trim().to_string()),
        uid,
        listen,
        advertise,
        network_token: token.trim().to_string(),
        node_key,
        cookie_sync,
        chrome_access: current.chrome_access,
        hubs,
        peers,
        allowed_ports: current.allowed_ports.clone(),
    })
}

fn launch_agent_domain(sys: &dyn System) -> String {
    format!("gui/{}", sys.uid().unwrap_or(501))
}

fn bootstrap_command_hint(plist_path: &Path, sys: &dyn System) -> String {
    format!("launchctl bootstrap {} \"{}\"", launch_agent_domain(sys), plist_path.display())
}

/// 重新加载并启动 macOS `LaunchAgent`。
///
/// `launchctl bootout` 异步卸载旧服务，紧接着 `bootstrap` 可能因旧 job 尚未完全退出而返回
/// `Bootstrap failed: 5: Input/output error`；这里做短暂重试避免该竞态。
fn activate_launch_agent(
    label: &str,
    plist_path: &Path,
    sys: &dyn System,
    summary: &mut InitSummary,
) {
    let domain = launch_agent_domain(sys);
    let target = format!("{domain}/{label}");
    let plist_str = plist_path.to_string_lossy().into_owned();
    let manual = bootstrap_command_hint(plist_path, sys);

    let _ = sys.run("launchctl", &["bootout", &target]);
    let _ = sys.run("launchctl", &["enable", &target]);

    let mut last_error: Option<String> = None;
    for attempt in 0..5 {
        match sys.run("launchctl", &["bootstrap", &domain, &plist_str]) {
            Ok(out) if out.success => {
                summary.action(format!("已启动 {label}（{domain}）"));
                return;
            }
            Ok(out) => {
                last_error = Some(out.stderr.trim().to_string());
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
            }
            Err(err) => {
                summary.warn(format!("无法执行 launchctl（{err:#}）；请手工执行: {manual}"));
                return;
            }
        }
    }
    summary.warn(format!(
        "launchctl bootstrap 失败: {}；请手工执行: {manual}",
        last_error.as_deref().unwrap_or("未知错误")
    ));
}

/// 停止旧服务的执行结果（用于区分“未加载”和真实失败）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum ServiceStopOutcome {
    /// 已停止（macOS 还会持久化禁用）。
    Stopped,
    /// 服务本来就没有加载 / 不存在。
    NotLoaded,
    /// 检测到非 abx 管理的同名服务，跳过操作。
    SkippedUnmanaged,
    /// dry-run：只输出计划。
    Planned,
    /// 停止或禁用失败，内部为告警详情。
    Failed(String),
}

fn command_error_text(out: &CommandOutput) -> String {
    let stderr = out.stderr.trim();
    if stderr.is_empty() {
        match out.code {
            Some(code) => format!("退出码 {code}"),
            None => "进程被信号终止".to_string(),
        }
    } else {
        stderr.to_string()
    }
}

/// 识别 `launchctl bootout` / `systemctl stop` 在服务本来不存在时返回的常见文案。
fn looks_not_loaded(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    [
        "no such process",
        "could not find",
        "couldn't find",
        "not loaded",
        "not found",
        "does not exist",
        "no such file",
        "could not find specified service",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern))
}

/// 停止并卸载可能残留的旧 macOS `LaunchAgent`，同时持久化禁用（跨登录/重启不自动加载）。
///
/// `existed` / `managed` 来自写入前读取到的 plist 内容：只有 abx 管理的旧 plist 才会被 bootout，
/// 避免误停用户自己创建的同名服务。
fn deactivate_launch_agent(
    label: &str,
    sys: &dyn System,
    dry_run: bool,
    existed: bool,
    managed: bool,
    summary: &mut InitSummary,
) -> ServiceStopOutcome {
    let domain = launch_agent_domain(sys);
    let target = format!("{domain}/{label}");
    if !existed {
        return ServiceStopOutcome::NotLoaded;
    }
    if !managed {
        if dry_run {
            summary.action(format!("检测到非 abx 管理的 {label}，将跳过停止"));
        } else {
            summary.warn(format!(
                "检测到非 abx 管理的 {label}，跳过停止；如需停用请手工执行: launchctl bootout {target}"
            ));
        }
        return ServiceStopOutcome::SkippedUnmanaged;
    }
    if dry_run {
        summary.action(format!("将停止并禁用可能残留的旧 {label}"));
        return ServiceStopOutcome::Planned;
    }

    let bootout = match sys.run("launchctl", &["bootout", &target]) {
        Ok(out) if out.success => ServiceStopOutcome::Stopped,
        Ok(out) if looks_not_loaded(&out.stderr) => ServiceStopOutcome::NotLoaded,
        Ok(out) => ServiceStopOutcome::Failed(format!(
            "launchctl bootout {target} 失败: {}",
            command_error_text(&out)
        )),
        Err(err) => ServiceStopOutcome::Failed(format!("无法执行 launchctl（{err:#}）")),
    };

    // 仅 bootout 在下次登录/重启时 launchd 仍可能自动加载 plist，因此必须持久化 disable；
    // 审批通过后的 activate_launch_agent 会重新 enable。
    let disable_error = match sys.run("launchctl", &["disable", &target]) {
        Ok(out) if out.success => None,
        Ok(out) => Some(command_error_text(&out)),
        Err(err) => Some(format!("{err:#}")),
    };
    if let Some(err) = &disable_error {
        summary.warn(format!(
            "launchctl disable {target} 失败: {err}；重启/重新登录后该服务可能被自动拉起，请手工执行: launchctl disable {target}"
        ));
    }

    match &bootout {
        ServiceStopOutcome::Stopped => {
            if disable_error.is_none() {
                summary.action(format!("已停止并禁用旧 {label}（{domain}）"));
            } else {
                summary.action(format!("已停止旧 {label}（{domain}）"));
            }
        }
        ServiceStopOutcome::NotLoaded => {
            if disable_error.is_none() {
                summary.action(format!("未发现已加载的旧 {label}（已禁用自动加载）"));
            } else {
                summary.action(format!("未发现已加载的旧 {label}"));
            }
        }
        ServiceStopOutcome::Failed(err) => {
            summary.warn(format!(
                "停止旧 {label} 失败: {err}；请手工执行: launchctl bootout {target} && launchctl disable {target}"
            ));
        }
        ServiceStopOutcome::SkippedUnmanaged | ServiceStopOutcome::Planned => {}
    }
    bootout
}

/// 停止并禁用 abx 管理的旧 systemd 用户单元（不触碰非托管同名服务）。
fn deactivate_systemd_unit(
    unit: &str,
    sys: &dyn System,
    dry_run: bool,
    existed: bool,
    managed: bool,
    summary: &mut InitSummary,
) -> ServiceStopOutcome {
    if !existed {
        if dry_run {
            summary.action(format!("将不启动 {unit}（当前未安装旧单元）"));
        }
        return ServiceStopOutcome::NotLoaded;
    }
    if !managed {
        if dry_run {
            summary.action(format!("检测到非 abx 管理的 {unit}，将跳过停止"));
        } else {
            summary.warn(format!(
                "检测到非 abx 管理的 {unit}，跳过停止；如需停用请手工执行: systemctl --user disable --now {unit}"
            ));
        }
        return ServiceStopOutcome::SkippedUnmanaged;
    }
    if dry_run {
        summary.action(format!("将停止并禁用可能残留的旧 {unit}"));
        return ServiceStopOutcome::Planned;
    }
    let mut errors: Vec<String> = Vec::new();
    for verb in ["stop", "disable"] {
        match sys.run("systemctl", &["--user", verb, unit]) {
            Ok(out) if out.success || looks_not_loaded(&out.stderr) => {}
            Ok(out) => errors
                .push(format!("systemctl --user {verb} {unit} 失败: {}", command_error_text(&out))),
            Err(err) => errors.push(format!("无法执行 systemctl（{err:#}）")),
        }
    }
    if errors.is_empty() {
        summary.action(format!("已停止并禁用旧 {unit}"));
        ServiceStopOutcome::Stopped
    } else {
        let detail = errors.join("；");
        summary.warn(format!("{detail}；请手工执行: systemctl --user disable --now {unit}"));
        ServiceStopOutcome::Failed(detail)
    }
}

fn cleanup_obsolete_node_launch_agent(
    is_hub: bool,
    sys: &dyn System,
    dry_run: bool,
    home: &Path,
    summary: &mut InitSummary,
) -> Result<()> {
    let (label, file) = if is_hub {
        (LAUNCH_AGENT_NODE_LABEL, LAUNCH_AGENT_NODE_FILE)
    } else {
        (LAUNCH_AGENT_HUB_LABEL, LAUNCH_AGENT_HUB_FILE)
    };
    let path = home.join("Library/LaunchAgents").join(file);
    let Some(text) = sys.read_to_string(&path)? else {
        return Ok(());
    };
    if !text.contains(PLIST_MARKER) {
        summary.action(format!("保留非 abx 管理的 LaunchAgent: {}", path.display()));
        return Ok(());
    }
    deactivate_launch_agent(label, sys, dry_run, true, true, summary);
    if dry_run {
        summary.action(format!("将删除不再需要的 LaunchAgent: {}", path.display()));
    } else {
        sys.remove_file(&path)?;
        summary.action(format!("删除不再需要的 LaunchAgent: {}", path.display()));
    }
    Ok(())
}

fn cleanup_obsolete_node_systemd_unit(
    is_hub: bool,
    sys: &dyn System,
    dry_run: bool,
    home: &Path,
    summary: &mut InitSummary,
) -> Result<()> {
    let unit = if is_hub { UNIT_ABX_NODE } else { UNIT_ABX_HUB };
    let path = home.join(".config/systemd/user").join(unit);
    let Some(text) = sys.read_to_string(&path)? else {
        return Ok(());
    };
    if !text.contains(MANAGED_MARKER) {
        summary.action(format!("保留非 abx 管理的单元: {}", path.display()));
        return Ok(());
    }
    deactivate_systemd_unit(unit, sys, dry_run, true, true, summary);
    if dry_run {
        summary.action(format!("将删除不再需要的 systemd 单元: {}", path.display()));
    } else {
        sys.remove_file(&path)?;
        summary.action(format!("删除不再需要的 systemd 单元: {}", path.display()));
    }
    Ok(())
}

fn install_node_service(
    is_hub: bool,
    sys: &dyn System,
    dry_run: bool,
    home: &Path,
    summary: &mut InitSummary,
) -> Result<()> {
    let abx_exe = sys.current_exe()?;
    if sys.is_macos() {
        // 先清理切换角色后不再需要的旧 LaunchAgent（hub ↔ node）。
        cleanup_obsolete_node_launch_agent(is_hub, sys, dry_run, home, summary)?;
        let (label, file, log_file) = if is_hub {
            (LAUNCH_AGENT_HUB_LABEL, LAUNCH_AGENT_HUB_FILE, "abx-hub.log")
        } else {
            (LAUNCH_AGENT_NODE_LABEL, LAUNCH_AGENT_NODE_FILE, "abx-node.log")
        };
        let plist_path = home.join("Library/LaunchAgents").join(file);
        let log_dir = home.join(".abx");
        let log_path = log_dir.join(log_file);
        // launchd 不会自动创建日志父目录，需在写 plist 前确保 ~/.abx 存在。
        if dry_run {
            summary.action(format!("将确保日志目录存在: {}", log_dir.display()));
        } else if !sys.exists(&log_dir) {
            sys.create_dir_all(&log_dir)?;
            summary.action(format!("创建日志目录: {}", log_dir.display()));
        }
        let plist = templates::node_launch_agent_plist(
            is_hub,
            &abx_exe,
            &log_path,
            &templates::default_path_env(home),
        );
        if sys.read_to_string(&plist_path)?.as_deref() == Some(plist.as_str()) {
            summary.action(format!("LaunchAgent 已是最新: {}", plist_path.display()));
        } else {
            summary.action(format!("写入 LaunchAgent: {}", plist_path.display()));
            if !dry_run {
                sys.write_file(&plist_path, &plist, 0o644)?;
            }
        }
        if dry_run {
            summary.action(format!("将执行: {}", bootstrap_command_hint(&plist_path, sys)));
        } else {
            activate_launch_agent(label, &plist_path, sys, summary);
        }
    } else {
        // 先清理切换角色后不再需要的旧 systemd 单元（hub ↔ node）。
        cleanup_obsolete_node_systemd_unit(is_hub, sys, dry_run, home, summary)?;
        let unit =
            templates::node_systemd_unit(is_hub, &abx_exe, &templates::default_path_env(home));
        let unit_path = home.join(".config/systemd/user").join(unit.name);
        if sys.read_to_string(&unit_path)?.as_deref() == Some(unit.content.as_str()) {
            summary.action(format!("systemd 单元已是最新: {}", unit_path.display()));
        } else {
            summary.action(format!("写入 systemd 单元: {}", unit_path.display()));
            if !dry_run {
                sys.write_file(&unit_path, &unit.content, 0o644)?;
            }
        }
        let manual = format!(
            "systemctl --user daemon-reload && systemctl --user enable --now {}",
            unit.name
        );
        if dry_run {
            summary.action(format!("将执行: {manual}"));
        } else {
            activate_systemd_units(&[unit.name], sys, &manual, summary);
        }
    }

    Ok(())
}

fn ensure_default_config(
    loaded: &LoadedConfig,
    sys: &dyn System,
    dry_run: bool,
    summary: &mut InitSummary,
) -> Result<()> {
    let config_path = &loaded.paths.config_path;
    if sys.read_to_string(config_path)?.is_some() {
        summary.action(format!("保留已有配置: {}", config_path.display()));
        return Ok(());
    }
    summary.action(format!("写入默认配置: {}", config_path.display()));
    if !dry_run {
        sys.write_file(config_path, &templates::default_config_toml(), 0o600)?;
    }
    Ok(())
}

fn ensure_agentcookie(
    loaded: &LoadedConfig,
    sys: &dyn System,
    downloader: &dyn Downloader,
    get_env: &dyn Fn(&str) -> Option<String>,
    dry_run: bool,
    summary: &mut InitSummary,
) -> Result<PathBuf> {
    if let Some(existing) = agentcookie::resolve_binary(&loaded.paths, get_env, sys) {
        summary.action(format!("agentcookie 已就绪: {}", existing.display()));
        return Ok(existing);
    }
    let managed = agentcookie::managed_binary_path(&loaded.paths);
    if dry_run {
        summary.action(format!(
            "下载并校验 agentcookie {} → {}",
            agentcookie::AGENTCOOKIE_VERSION,
            managed.display()
        ));
        return Ok(managed);
    }
    summary.action(format!(
        "正在下载并校验 agentcookie v{}（首次安装，请稍候）...",
        agentcookie::AGENTCOOKIE_VERSION
    ));
    let installed = agentcookie::ensure_installed(&loaded.paths, sys, downloader, get_env)?;
    summary.action(format!("已下载并校验 agentcookie: {}", installed.display()));
    Ok(installed)
}

fn ensure_agentcookie_blocklist(
    sys: &dyn System,
    dry_run: bool,
    home: &Path,
    summary: &mut InitSummary,
) -> Result<()> {
    let blocklist_path = home.join(".config/agentcookie/blocklist.yaml");
    if sys.read_to_string(&blocklist_path)?.is_none() {
        summary.action(format!(
            "写入 blocklist.yaml（policy: blocklist，默认同步全部域名）: {}",
            blocklist_path.display()
        ));
        if !dry_run {
            sys.write_file(&blocklist_path, &templates::blocklist_yaml_template(), 0o600)?;
        }
    }
    Ok(())
}

/// 安装仅负责把 sidecar 增量注入活跃 session 的 `abx watch` 常驻服务。
fn install_watch_service(
    sys: &dyn System,
    dry_run: bool,
    home: &Path,
    summary: &mut InitSummary,
) -> Result<()> {
    let abx_exe = sys.current_exe()?;
    if sys.is_macos() {
        let log_dir = home.join(".abx");
        if dry_run {
            summary.action(format!("将确保日志目录存在: {}", log_dir.display()));
        } else if !sys.exists(&log_dir) {
            sys.create_dir_all(&log_dir)?;
            summary.action(format!("创建日志目录: {}", log_dir.display()));
        }
        let path_env = templates::default_path_env(home);
        let plist = templates::watch_launch_agent_plist(
            &abx_exe,
            &log_dir.join("abx-watch.log"),
            &path_env,
        );
        let plist_path = home.join("Library/LaunchAgents").join(LAUNCH_AGENT_WATCH_FILE);
        let existing = sys.read_to_string(&plist_path)?;
        if existing.as_deref() == Some(plist.as_str()) {
            summary.action(format!("LaunchAgent 已是最新: {}", plist_path.display()));
        } else {
            let verb = if dry_run { "将写入 LaunchAgent" } else { "写入 LaunchAgent" };
            summary.action(format!("{verb}: {}", plist_path.display()));
            if !dry_run {
                sys.write_file(&plist_path, &plist, 0o644)?;
            }
        }
        if dry_run {
            summary.action(format!("将执行: {}", bootstrap_command_hint(&plist_path, sys)));
        } else {
            activate_launch_agent(LAUNCH_AGENT_WATCH_LABEL, &plist_path, sys, summary);
        }
        return Ok(());
    }
    let units = templates::systemd_units(None, &abx_exe, &templates::default_path_env(home));
    let units_dir = home.join(".config/systemd/user");
    let mut unit_names = Vec::new();
    for unit in &units {
        unit_names.push(unit.name);
        let path = units_dir.join(unit.name);
        let existing = sys.read_to_string(&path)?;
        if existing.as_deref() == Some(unit.content.as_str()) {
            summary.action(format!("systemd 单元已是最新: {}", path.display()));
            continue;
        }
        let verb = if dry_run { "将写入 systemd 单元" } else { "写入 systemd 单元" };
        summary.action(format!("{verb}: {}", path.display()));
        if !dry_run {
            sys.write_file(&path, &unit.content, 0o644)?;
        }
    }
    let manual = format!(
        "systemctl --user daemon-reload && systemctl --user enable --now {}",
        unit_names.join(" ")
    );
    if dry_run {
        summary.action("将执行: systemctl --user daemon-reload");
        for name in &unit_names {
            summary.action(format!("将执行: systemctl --user enable --now {name}"));
        }
    } else {
        activate_systemd_units(&unit_names, sys, &manual, summary);
    }
    summary.warn("systemd user 单元里的 PATH 为通用默认值；如 agent-browser / node 安装在其他目录，请编辑单元中的 Environment=PATH=...");
    Ok(())
}

/// 清理旧版 agentcookie source/sink/每目标 source 服务与不再需要的 watch；只处理带 abx 托管标记的文件。
#[allow(clippy::too_many_lines)]
fn cleanup_obsolete_cookie_services(
    sys: &dyn System,
    dry_run: bool,
    home: &Path,
    node_cfg: &abx_core::config::NodeConfig,
    summary: &mut InitSummary,
) -> Result<()> {
    use abx_core::config::CookieSyncMode;

    let mode = node_cfg.cookie_sync;
    if sys.is_macos() {
        let keep_watch = mode == CookieSyncMode::Sink;
        let mut entries: Vec<(String, String, bool)> = vec![
            (LAUNCH_AGENT_LABEL.to_string(), LAUNCH_AGENT_FILE.to_string(), false),
            (LAUNCH_AGENT_SINK_LABEL.to_string(), LAUNCH_AGENT_SINK_FILE.to_string(), false),
            (LAUNCH_AGENT_WATCH_LABEL.to_string(), LAUNCH_AGENT_WATCH_FILE.to_string(), keep_watch),
        ];
        let prefix = format!("{LAUNCH_AGENT_LABEL}.");
        for file in sys.list_dir(&home.join("Library/LaunchAgents"))? {
            if let Some(stem) = file.strip_suffix(".plist")
                && stem.starts_with(&prefix)
            {
                entries.push((stem.to_string(), file, false));
            }
        }
        entries.sort();
        entries.dedup_by(|a, b| a.1 == b.1);
        for (label, file, keep) in entries {
            if keep {
                continue;
            }
            let path = home.join("Library/LaunchAgents").join(&file);
            let Some(text) = sys.read_to_string(&path)? else {
                continue;
            };
            if !text.contains(PLIST_MARKER) {
                summary.action(format!("保留非 abx 管理的 LaunchAgent: {}", path.display()));
                continue;
            }
            if dry_run {
                summary.action(format!("将停止并删除不再需要的 LaunchAgent: {}", path.display()));
                continue;
            }
            let domain = launch_agent_domain(sys);
            let target = format!("{domain}/{label}");
            match sys.run("launchctl", &["bootout", &target]) {
                Ok(out) if out.success => {
                    summary.action(format!("已停止旧 LaunchAgent（{target}）"));
                }
                Ok(out) if looks_not_loaded(&out.stderr) => {}
                Ok(out) => summary.warn(format!(
                    "停止旧 LaunchAgent（{target}）失败: {}；请手工执行: launchctl bootout {target}",
                    command_error_text(&out)
                )),
                Err(err) => summary.warn(format!("无法执行 launchctl（{err:#}）")),
            }
            match sys.run("launchctl", &["disable", &target]) {
                Ok(out) if out.success || looks_not_loaded(&out.stderr) => {}
                Ok(out) => summary.warn(format!(
                    "launchctl disable {target} 失败: {}；请手工执行: launchctl disable {target}",
                    command_error_text(&out)
                )),
                Err(err) => summary.warn(format!("无法执行 launchctl（{err:#}）")),
            }
            summary.action(format!("删除不再需要的 LaunchAgent: {}", path.display()));
            sys.remove_file(&path)?;
        }
        return Ok(());
    }

    let keep_watch = mode == CookieSyncMode::Sink;
    let mut removed_any = false;
    for (unit, keep) in [(UNIT_AGENTCOOKIE_SINK, false), (UNIT_ABX_WATCH, keep_watch)] {
        if keep {
            continue;
        }
        let path = home.join(".config/systemd/user").join(unit);
        let Some(text) = sys.read_to_string(&path)? else {
            continue;
        };
        if !text.contains(MANAGED_MARKER) {
            summary.action(format!("保留非 abx 管理的单元: {}", path.display()));
            continue;
        }
        if dry_run {
            summary.action(format!("将停止并删除不再需要的 systemd 单元: {}", path.display()));
            continue;
        }
        deactivate_systemd_unit(unit, sys, false, true, true, summary);
        summary.action(format!("删除不再需要的 systemd 单元: {}", path.display()));
        sys.remove_file(&path)?;
        removed_any = true;
    }
    if removed_any {
        match sys.run("systemctl", &["--user", "daemon-reload"]) {
            Ok(out) if out.success => summary.action("已执行: systemctl --user daemon-reload"),
            Ok(out) => summary.warn(format!(
                "systemctl --user daemon-reload 失败: {}；请手工执行: systemctl --user daemon-reload",
                command_error_text(&out)
            )),
            Err(err) => summary.warn(format!(
                "无法执行 systemctl（{err:#}）；请手工执行: systemctl --user daemon-reload"
            )),
        }
    }
    Ok(())
}

/// 在 `abx node hub ...` / `abx node peer ...` 后清理旧版服务并确保 sink 的 watch 服务就绪。
///
/// # Errors
///
/// 读写配置/服务文件或重启服务失败时返回错误。
pub fn refresh_cookie_configuration(
    loaded: &LoadedConfig,
    sys: &dyn System,
    dry_run: bool,
) -> Result<InitSummary> {
    let mut summary = InitSummary {
        role: "cookie-sync".to_string(),
        dry_run,
        actions: Vec::new(),
        warnings: Vec::new(),
        live: false,
    };
    let home = loaded.paths.home.as_path();
    let node_cfg = &loaded.config.node;
    cleanup_obsolete_cookie_services(sys, dry_run, home, node_cfg, &mut summary)?;
    match node_cfg.cookie_sync {
        abx_core::config::CookieSyncMode::Off => {
            summary.action("cookie 同步已关闭，未创建/启动 cookie 服务");
        }
        abx_core::config::CookieSyncMode::Source => {
            if !sys.is_macos() {
                return Err(anyhow!("cookie source 仅支持 macOS（Google Chrome 所在机器）"));
            }
            ensure_agentcookie_blocklist(sys, dry_run, home, &mut summary)?;
            summary.action(format!(
                "source 目标配置已更新（启用 {} 个），由运行中的 abx node 守护进程自动生效",
                crate::cookie_sync::enabled_target_count(node_cfg)
            ));
        }
        abx_core::config::CookieSyncMode::Sink => {
            install_watch_service(sys, dry_run, home, &mut summary)?;
        }
    }
    Ok(summary)
}

fn install_abw_and_skill(
    loaded: &LoadedConfig,
    home: &Path,
    sys: &dyn System,
    dry_run: bool,
    summary: &mut InitSummary,
) -> Result<()> {
    ensure_abw_installed(home, sys, dry_run, summary)?;
    install_skill_report(loaded, sys, dry_run, summary);
    Ok(())
}

fn activate_systemd_units(
    unit_names: &[&str],
    sys: &dyn System,
    manual: &str,
    summary: &mut InitSummary,
) {
    let mut systemd_ok = true;
    match sys.run("systemctl", &["--user", "daemon-reload"]) {
        Ok(out) if out.success => {
            summary.action("已执行: systemctl --user daemon-reload");
        }
        Ok(out) => {
            systemd_ok = false;
            summary.warn(format!(
                "systemctl --user daemon-reload 失败: {}；请手工执行: {manual}",
                out.stderr.trim()
            ));
        }
        Err(err) => {
            systemd_ok = false;
            summary.warn(format!("无法执行 systemctl（{err:#}）；请手工执行: {manual}"));
        }
    }
    if !systemd_ok {
        return;
    }
    for name in unit_names {
        match sys.run("systemctl", &["--user", "enable", "--now", name]) {
            Ok(out) if out.success => summary.action(format!("已启用并启动: {name}")),
            Ok(out) => summary.warn(format!(
                "systemctl --user enable --now {name} 失败: {}；请手工执行: {manual}",
                out.stderr.trim()
            )),
            Err(err) => {
                summary.warn(format!("无法执行 systemctl（{err:#}）；请手工执行: {manual}"));
            }
        }
    }
}

fn ensure_abw_installed(
    home: &Path,
    sys: &dyn System,
    dry_run: bool,
    summary: &mut InitSummary,
) -> Result<()> {
    let exe = sys.current_exe()?;
    let sibling = exe.with_file_name(if cfg!(windows) { "abw.exe" } else { "abw" });
    install_abw_link(&sibling, &home.join(".local/bin/abw"), sys, dry_run, summary)
}

fn install_abw_link(
    sibling: &Path,
    target: &Path,
    sys: &dyn System,
    dry_run: bool,
    summary: &mut InitSummary,
) -> Result<()> {
    let conflict_hint = || {
        format!(
            "保留已有的 {}（可能是旧副本或其他安装的链接），未覆盖。用 type -a abw 检查 PATH；如需使用与当前 abx 配套的 {}，请调整 PATH，或确认归属、备份并移开旧入口后按原角色重跑 abx init。",
            target.display(),
            sibling.display()
        )
    };
    let link = sys.read_link(target)?;
    if sibling != target
        && link.as_deref() != Some(sibling)
        && (link.is_some() || sys.exists(target))
    {
        summary.warn(conflict_hint());
        return Ok(());
    }
    if !sys.exists(sibling) {
        summary.warn(format!(
            "未在同目录找到 abw（{}），跳过安装；请从安装当前 abx 的渠道重新安装完整的 abx/abw 配套版本。",
            sibling.display()
        ));
        return Ok(());
    }
    if sibling == target {
        summary.action(format!("abw 已位于 abx 同目录，无需安装链接: {}", target.display()));
    } else if link.as_deref() == Some(sibling) {
        summary.action(format!("abw 已使用当前安装目录的版本: {}", sibling.display()));
    } else if dry_run || sys.symlink_if_absent(sibling, target)? {
        summary.action(format!("安装 abw 链接: {} → {}", target.display(), sibling.display()));
    } else {
        // 预检后路径被其他安装占用：symlink 本身不会替换它。
        summary.warn(conflict_hint());
    }
    Ok(())
}

fn install_skill_report(
    loaded: &LoadedConfig,
    sys: &dyn System,
    dry_run: bool,
    summary: &mut InitSummary,
) {
    let opts = SkillInstallOptions { force: true, dry_run };
    match skill::install(loaded, &opts, None, sys) {
        Ok(out) => {
            if !out.changed {
                summary.action(format!("skill 已是最新: {}", out.path.display()));
                return;
            }
            let verb = if dry_run { "将安装 skill" } else { "已安装 skill" };
            if let Some(backup) = &out.backup {
                summary.action(format!("备份旧 skill → {}", backup.display()));
            }
            summary.action(format!("{verb}: {}", out.path.display()));
        }
        Err(err) => summary.warn(format!("安装 skill 失败（忽略）: {err:#}")),
    }
}

/// 执行 `abx uninstall`：撤销 abx 生成的 `systemd` 单元 / `LaunchAgent` / 带标记的配置，并恢复/删除 skill。
///
/// # Errors
///
/// 列出或读写文件失败时返回错误。
pub fn run_uninstall(
    loaded: &LoadedConfig,
    dry_run: bool,
    sys: &dyn System,
) -> Result<InitSummary> {
    let mut summary = InitSummary {
        role: "uninstall".to_string(),
        dry_run,
        actions: Vec::new(),
        warnings: Vec::new(),
        live: false,
    };
    let home = loaded.paths.home.as_path();
    uninstall_systemd_units(home, dry_run, sys, &mut summary)?;
    uninstall_launch_agent(home, dry_run, sys, &mut summary)?;
    uninstall_managed_configs(loaded, dry_run, sys, &mut summary)?;
    uninstall_skill(loaded, dry_run, sys, &mut summary);
    summary.action(format!(
        "保留数据目录（含托管的 agentcookie 二进制）: {}",
        loaded.paths.data_dir.display()
    ));
    Ok(summary)
}

fn uninstall_systemd_units(
    home: &Path,
    dry_run: bool,
    sys: &dyn System,
    summary: &mut InitSummary,
) -> Result<()> {
    let units_dir = home.join(".config/systemd/user");
    let mut removed_units: Vec<&str> = Vec::new();
    for name in [UNIT_AGENTCOOKIE_SINK, UNIT_ABX_WATCH, UNIT_ABX_HUB, UNIT_ABX_NODE] {
        let path = units_dir.join(name);
        let Some(text) = sys.read_to_string(&path)? else {
            continue;
        };
        if !text.contains(MANAGED_MARKER) {
            summary.action(format!("保留非 abx 管理的单元: {}", path.display()));
            continue;
        }
        summary.action(format!("删除 systemd 单元: {}", path.display()));
        removed_units.push(name);
        if !dry_run {
            sys.remove_file(&path)?;
        }
    }
    if removed_units.is_empty() || dry_run {
        return Ok(());
    }
    let manual_reload = "systemctl --user daemon-reload";
    let mut systemctl_failed = false;
    for name in &removed_units {
        match sys.run("systemctl", &["--user", "disable", "--now", name]) {
            Ok(out) if out.success => summary.action(format!("已停止并禁用: {name}")),
            Ok(out) => summary
                .warn(format!("systemctl --user disable --now {name} 失败: {}", out.stderr.trim())),
            Err(err) => {
                systemctl_failed = true;
                summary.warn(format!("无法执行 systemctl（{err:#}）"));
            }
        }
    }
    match sys.run("systemctl", &["--user", "daemon-reload"]) {
        Ok(out) if out.success => summary.action("已执行: systemctl --user daemon-reload"),
        Ok(_) | Err(_) => systemctl_failed = true,
    }
    if systemctl_failed {
        summary.warn(format!("请手工执行: {manual_reload}"));
    }
    Ok(())
}

fn uninstall_launch_agent(
    home: &Path,
    dry_run: bool,
    sys: &dyn System,
    summary: &mut InitSummary,
) -> Result<()> {
    let domain = format!("gui/{}", sys.uid().unwrap_or(501));
    let mut plists: Vec<(String, String)> = [
        (LAUNCH_AGENT_FILE, LAUNCH_AGENT_LABEL),
        (LAUNCH_AGENT_HUB_FILE, LAUNCH_AGENT_HUB_LABEL),
        (LAUNCH_AGENT_NODE_FILE, LAUNCH_AGENT_NODE_LABEL),
        (LAUNCH_AGENT_SINK_FILE, LAUNCH_AGENT_SINK_LABEL),
        (LAUNCH_AGENT_WATCH_FILE, LAUNCH_AGENT_WATCH_LABEL),
    ]
    .into_iter()
    .map(|(file, label)| (file.to_string(), label.to_string()))
    .collect();
    let prefix = format!("{LAUNCH_AGENT_LABEL}.");
    for file in sys.list_dir(&home.join("Library/LaunchAgents"))? {
        if let Some(stem) = file.strip_suffix(".plist").map(str::to_string)
            && stem.starts_with(&prefix)
        {
            plists.push((file, stem));
        }
    }
    plists.sort();
    plists.dedup();
    for (file, label) in plists {
        let plist_path = home.join("Library/LaunchAgents").join(&file);
        let Some(text) = sys.read_to_string(&plist_path)? else {
            continue;
        };
        if !text.contains(PLIST_MARKER) {
            summary.action(format!("保留非 abx 管理的 LaunchAgent: {}", plist_path.display()));
            continue;
        }
        summary.action(format!("删除 LaunchAgent: {}", plist_path.display()));
        if dry_run {
            continue;
        }
        let target = format!("{domain}/{label}");
        match sys.run("launchctl", &["bootout", &target]) {
            Ok(out) if out.success => summary.action(format!("已停止 LaunchAgent（{target}）")),
            Ok(_) => {}
            Err(err) => summary.warn(format!("无法执行 launchctl（{err:#}）")),
        }
        sys.remove_file(&plist_path)?;
    }
    Ok(())
}

fn uninstall_managed_configs(
    loaded: &LoadedConfig,
    dry_run: bool,
    sys: &dyn System,
    summary: &mut InitSummary,
) -> Result<()> {
    let home = loaded.paths.home.as_path();
    for path in [
        loaded.paths.config_path.clone(),
        home.join(".config/agentcookie/sink.yaml"),
        home.join(".config/agentcookie/source.yaml"),
        home.join(".config/agentcookie/blocklist.yaml"),
    ] {
        let Some(text) = sys.read_to_string(&path)? else {
            continue;
        };
        if text.contains(MANAGED_MARKER) {
            summary.action(format!("删除 abx 生成的配置: {}", path.display()));
            if !dry_run {
                sys.remove_file(&path)?;
            }
        } else {
            summary.action(format!("保留用户自有配置: {}", path.display()));
        }
    }
    Ok(())
}

fn uninstall_skill(
    loaded: &LoadedConfig,
    dry_run: bool,
    sys: &dyn System,
    summary: &mut InitSummary,
) {
    match skill::uninstall(loaded, dry_run, sys) {
        Ok(out) if out.preserved_unmanaged => {
            summary.action(format!("保留非 abx 管理的 skill: {}", out.path.display()));
        }
        Ok(out) if out.changed => {
            if let Some(restored) = &out.restored_from {
                summary.action(format!(
                    "恢复 skill 备份: {} → {}",
                    restored.display(),
                    out.path.display()
                ));
            } else {
                summary.action(format!("删除 skill: {}", out.path.display()));
            }
        }
        Ok(_) => summary.action("未发现已安装的 skill"),
        Err(err) => summary.warn(format!("卸载 skill 失败（忽略）: {err:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::CommandOutput;
    use abx_core::config::{Config, CookieSyncMode, DomainRules};
    use abx_core::paths::Paths;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct FakeSys {
        files: RefCell<BTreeMap<PathBuf, String>>,
        links: RefCell<BTreeMap<PathBuf, PathBuf>>,
        dirs: RefCell<BTreeMap<PathBuf, Vec<String>>>,
        created_dirs: RefCell<Vec<PathBuf>>,
        commands: RefCell<Vec<String>>,
        is_macos: bool,
        fail_systemctl: Cell<bool>,
        uid: Option<u32>,
        hostname: Option<String>,
    }

    impl FakeSys {
        fn seed(&self, path: &Path, content: &str) {
            self.files.borrow_mut().insert(path.to_path_buf(), content.to_string());
            if let Some(parent) = path.parent() {
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let mut dirs = self.dirs.borrow_mut();
                let entries = dirs.entry(parent.to_path_buf()).or_default();
                if !entries.contains(&name) {
                    entries.push(name);
                }
            }
        }

        fn get(&self, path: &Path) -> Option<String> {
            self.files.borrow().get(path).cloned()
        }
    }

    impl System for FakeSys {
        fn symlink_if_absent(&self, src: &Path, dst: &Path) -> Result<bool> {
            if self.exists(dst) || self.links.borrow().contains_key(dst) {
                return Ok(false);
            }
            self.links.borrow_mut().insert(dst.to_owned(), src.to_owned());
            Ok(true)
        }
        fn read_link(&self, path: &Path) -> Result<Option<PathBuf>> {
            Ok(self.links.borrow().get(path).cloned())
        }
        fn read_to_string(&self, path: &Path) -> Result<Option<String>> {
            Ok(self.get(path))
        }
        fn write_file(&self, path: &Path, content: &str, _mode: u32) -> Result<()> {
            self.seed(path, content);
            Ok(())
        }
        fn remove_file(&self, path: &Path) -> Result<()> {
            self.files.borrow_mut().remove(path);
            if let Some(parent) = path.parent() {
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                if let Some(entries) = self.dirs.borrow_mut().get_mut(parent) {
                    entries.retain(|entry| entry != &name);
                }
            }
            Ok(())
        }
        fn copy_file(&self, src: &Path, dst: &Path, _mode: u32) -> Result<()> {
            let content =
                self.get(src).ok_or_else(|| anyhow!("源文件不存在: {}", src.display()))?;
            self.seed(dst, &content);
            Ok(())
        }
        fn exists(&self, path: &Path) -> bool {
            self.files.borrow().contains_key(path)
        }
        fn list_dir(&self, dir: &Path) -> Result<Vec<String>> {
            Ok(self.dirs.borrow().get(dir).cloned().unwrap_or_default())
        }
        fn create_dir_all(&self, path: &Path) -> Result<()> {
            self.created_dirs.borrow_mut().push(path.to_path_buf());
            self.dirs.borrow_mut().entry(path.to_path_buf()).or_default();
            Ok(())
        }
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput> {
            self.commands.borrow_mut().push(format!("{program} {}", args.join(" ")));
            let failure = program == "systemctl" && self.fail_systemctl.get();
            Ok(CommandOutput {
                code: Some(i32::from(failure)),
                success: !failure,
                stdout: String::new(),
                stderr: if failure {
                    "Failed to connect to bus".to_string()
                } else {
                    String::new()
                },
            })
        }
        fn is_macos(&self) -> bool {
            self.is_macos
        }
        fn current_exe(&self) -> Result<PathBuf> {
            Ok(PathBuf::from("/fake/bin/abx"))
        }
        fn uid(&self) -> Option<u32> {
            self.uid
        }
        fn hostname(&self) -> Option<String> {
            self.hostname.clone()
        }
    }

    struct NoopDownloader;
    impl Downloader for NoopDownloader {
        fn fetch_text(&self, _url: &str) -> Result<String> {
            Err(anyhow!("测试不应触发下载"))
        }
        fn download(&self, _url: &str, _dest: &Path) -> Result<()> {
            Err(anyhow!("测试不应触发下载"))
        }
    }

    fn loaded_in(home: &Path) -> LoadedConfig {
        let paths = Paths::resolve(home, |_| None);
        LoadedConfig {
            config: Config::default(),
            paths,
            rules: DomainRules::default(),
            max_cookies: 3000,
        }
    }

    fn seed_agentcookie(loaded: &LoadedConfig, sys: &FakeSys) {
        sys.seed(&agentcookie::managed_binary_path(&loaded.paths), "#!/bin/sh\nexit 0\n");
    }

    fn seed_abw(sys: &FakeSys) {
        sys.seed(Path::new("/fake/bin/abw"), "binary");
    }

    #[cfg(unix)]
    #[test]
    fn fresh_abw_link_tracks_package_upgrades_without_reinit() {
        let home = tempfile::tempdir().unwrap();
        let sibling = home.path().join("packaged-abw");
        let target = home.path().join(".local/bin/abw");
        let sys = crate::system::RealSystem;
        std::fs::write(&sibling, b"v1").unwrap();
        let mut summary = InitSummary::default();
        install_abw_link(&sibling, &target, &sys, true, &mut summary).unwrap();
        assert!(!home.path().join(".local").exists());
        install_abw_link(&sibling, &target, &sys, false, &mut summary).unwrap();
        assert_eq!(std::fs::read_link(&target).unwrap(), sibling);
        let upgrade = home.path().join("new-abw");
        std::fs::write(&upgrade, b"v2").unwrap();
        std::fs::rename(upgrade, &sibling).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"v2");
        install_abw_link(&sibling, &target, &sys, false, &mut summary).unwrap();
        assert_eq!(summary.warnings, [] as [String; 0]);
    }

    #[cfg(unix)]
    #[test]
    fn abw_install_preserves_unknown_files_and_links_even_if_dangling() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let sibling = home.path().join("packaged-abw");
        let user_file = home.path().join("user-abw");
        let linked = home.path().join("linked-abw");
        let dangling = home.path().join("dangling-abw");
        let missing = home.path().join("missing");
        let sys = crate::system::RealSystem;
        std::fs::write(&sibling, b"v2").unwrap();
        std::fs::write(&user_file, b"user copy").unwrap();
        symlink(&user_file, &linked).unwrap();
        symlink(&missing, &dangling).unwrap();
        for path in [&user_file, &linked, &dangling] {
            let mut summary = InitSummary::default();
            install_abw_link(&sibling, path, &sys, false, &mut summary).unwrap();
            assert!(summary.warnings.iter().any(|w| w.contains("type -a abw")));
            // 并发占位（预检之后才出现的文件/链接）同样不可覆盖。
            assert!(!sys.symlink_if_absent(&sibling, path).unwrap());
        }
        assert_eq!(std::fs::read_link(linked).unwrap(), user_file);
        assert_eq!(std::fs::read_link(dangling).unwrap(), missing);
        assert_eq!(std::fs::read(user_file).unwrap(), b"user copy");
        assert!(!missing.exists());
    }

    fn node_opts() -> InitOptions {
        InitOptions { role: Some("node".into()), ..InitOptions::default() }
    }

    fn loaded_with_hub(home: &Path, name: &str, address: &str) -> LoadedConfig {
        let mut loaded = loaded_in(home);
        loaded.config.node.hubs.push(abx_core::config::NodeHub {
            uid: String::new(),
            name: name.to_string(),
            key_salt: String::new(),
            address: address.to_string(),
            network_token: "tok".into(),
        });
        loaded.config.node.peers.push(abx_core::config::NodePeer {
            name: name.to_string(),
            hub: name.to_string(),
            node_id: "hub".to_string(),
            node_uid: String::new(),
            enabled: true,
            send_cookie: true,
            allow_chrome: false,
        });
        loaded
    }

    #[test]
    fn role_parse_accepts_only_hub_and_node() {
        assert_eq!(Role::parse("hub").unwrap(), Role::Hub);
        assert_eq!(Role::parse("node").unwrap(), Role::Node);
        assert!(Role::parse("source").is_err());
        assert!(Role::parse("sink").is_err());
    }

    #[test]
    fn init_node_without_hub_succeeds_and_defers_hub_connection() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let summary =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        let config = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(config.node.hubs, [] as [abx_core::config::NodeHub; 0]);
        assert!(
            summary.actions.iter().any(|a| a.contains("尚未配置 hub")),
            "{:?}",
            summary.actions
        );
        assert!(sys.exists(&home.path().join(".config/systemd/user").join(UNIT_ABX_NODE)));
    }

    #[test]
    fn init_node_linux_sink_installs_watch_only_and_no_agentcookie_sink() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { hostname: Some("linux-1".into()), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let summary =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        let config = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(config.node.cookie_sync, CookieSyncMode::Sink);
        assert!(config.allowed_target_ports().contains(&abx_core::config::COOKIE_SINK_PORT));
        assert!(sys.get(&home.path().join(".config/agentcookie/sink.yaml")).is_none());
        assert!(sys.get(&home.path().join(".config/systemd/user").join(UNIT_ABX_WATCH)).is_some());
        assert!(sys.get(&home.path().join(".config/systemd/user").join(UNIT_ABX_NODE)).is_some());
        assert!(
            sys.get(&home.path().join(".config/systemd/user").join(UNIT_AGENTCOOKIE_SINK))
                .is_none()
        );
        let commands = sys.commands.borrow().clone();
        assert!(commands.iter().any(|c| c == "systemctl --user daemon-reload"));
        assert!(commands.iter().any(|c| c.contains("enable --now") && c.contains(UNIT_ABX_WATCH)));
        assert!(!commands.iter().any(|c| c.contains(UNIT_AGENTCOOKIE_SINK)));
        assert!(
            summary.actions.iter().any(|a| a.contains("不再安装 agentcookie-sink 服务")),
            "{:?}",
            summary.actions
        );

        // 幂等：再次 init 不重复写入
        sys.commands.borrow_mut().clear();
        let second =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(second.actions.iter().any(|a| a.contains("systemd 单元已是最新")));
    }

    #[test]
    fn init_node_macos_source_prepares_reader_only_and_removes_legacy_services() {
        let home = tempfile::tempdir().unwrap();
        let mut loaded = loaded_with_hub(home.path(), "win11", "10.66.0.5:7940");
        loaded.config.node.hubs[0].network_token = "tok-win".into();
        loaded.config.node.peers.push(abx_core::config::NodePeer {
            name: "paused".into(),
            hub: "win11".into(),
            node_id: "n37".into(),
            node_uid: String::new(),
            enabled: false,
            send_cookie: true,
            allow_chrome: false,
        });
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let launch_dir = home.path().join("Library/LaunchAgents");
        let old_source = launch_dir.join(LAUNCH_AGENT_FILE);
        let old_target = launch_dir.join(format!("{LAUNCH_AGENT_LABEL}.n37.plist"));
        let old_sink = launch_dir.join(LAUNCH_AGENT_SINK_FILE);
        for path in [&old_source, &old_target, &old_sink] {
            sys.seed(path, &format!("{PLIST_MARKER}\n<plist>old</plist>\n"));
        }
        sys.seed(
            &home.path().join(".config/agentcookie/targets/win11/source.yaml"),
            "stale: true\n",
        );

        let mut opts = node_opts();
        opts.node_id = Some("mac-1".into());
        let summary = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert_eq!(summary.role, "node");
        let config = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(config.node.cookie_sync, CookieSyncMode::Source);
        assert_eq!(config.node.peers.len(), 2, "已有 peers 应保留");
        assert!(sys.get(&home.path().join(".config/agentcookie/blocklist.yaml")).is_some());
        assert!(sys.get(&home.path().join(".config/agentcookie/source.yaml")).is_none());
        assert!(!sys.exists(&old_source));
        assert!(!sys.exists(&old_target));
        assert!(!sys.exists(&old_sink));
        // 新链路不再为 source 安装 watch
        assert!(!sys.exists(&launch_dir.join(LAUNCH_AGENT_WATCH_FILE)));
        assert!(sys.exists(&launch_dir.join(LAUNCH_AGENT_NODE_FILE)));
        let commands = sys.commands.borrow().clone();
        assert!(
            commands
                .iter()
                .any(|c| c == "launchctl bootout gui/501/com.yinhangfeng.agentcookie-source")
        );
        assert!(
            summary.actions.iter().any(|a| a.contains("agentcookie 仅用于本机 Chrome 读取")),
            "{:?}",
            summary.actions
        );
    }

    #[test]
    fn init_node_macos_sink_installs_watch_and_removes_old_sink() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let launch_dir = home.path().join("Library/LaunchAgents");
        let old_sink = launch_dir.join(LAUNCH_AGENT_SINK_FILE);
        sys.seed(&old_sink, &format!("{PLIST_MARKER}\n<plist>old</plist>\n"));
        let mut opts = node_opts();
        opts.node_id = Some("mac-sink".into());
        opts.cookie_sync = Some("sink".into());
        let summary = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(!sys.exists(&old_sink));
        assert!(sys.exists(&launch_dir.join(LAUNCH_AGENT_WATCH_FILE)));
        assert!(sys.get(&home.path().join(".config/agentcookie/sink.yaml")).is_none());
        assert!(summary.actions.iter().any(|a| a.contains("不再安装 agentcookie-sink 服务")));
    }

    #[test]
    fn cookie_off_cleans_managed_legacy_and_watch_but_keeps_unmanaged() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        let unit_dir = home.path().join(".config/systemd/user");
        for unit in [UNIT_AGENTCOOKIE_SINK, UNIT_ABX_WATCH] {
            sys.seed(&unit_dir.join(unit), &format!("{MANAGED_MARKER}\n[Unit]\n"));
        }
        sys.seed(&unit_dir.join("user.service"), "[Unit]\n");
        let mut opts = node_opts();
        opts.cookie_sync = Some("off".into());
        run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(!sys.exists(&unit_dir.join(UNIT_AGENTCOOKIE_SINK)));
        assert!(!sys.exists(&unit_dir.join(UNIT_ABX_WATCH)));
        assert!(sys.exists(&unit_dir.join("user.service")));
    }

    #[test]
    fn cookie_off_cleans_managed_mac_services_but_keeps_unmanaged() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        let dir = home.path().join("Library/LaunchAgents");
        for file in [
            LAUNCH_AGENT_FILE,
            LAUNCH_AGENT_SINK_FILE,
            LAUNCH_AGENT_WATCH_FILE,
            "com.yinhangfeng.agentcookie-source.lan.plist",
        ] {
            sys.seed(&dir.join(file), &format!("{PLIST_MARKER}\n<plist/>\n"));
        }
        sys.seed(&dir.join("com.example.other.plist"), "<plist/>\n");
        let mut opts = node_opts();
        opts.cookie_sync = Some("off".into());
        run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(!sys.exists(&dir.join(LAUNCH_AGENT_FILE)));
        assert!(!sys.exists(&dir.join(LAUNCH_AGENT_SINK_FILE)));
        assert!(!sys.exists(&dir.join(LAUNCH_AGENT_WATCH_FILE)));
        assert!(!sys.exists(&dir.join("com.yinhangfeng.agentcookie-source.lan.plist")));
        assert!(sys.exists(&dir.join("com.example.other.plist")));
    }

    #[test]
    fn refresh_cookie_configuration_handles_sink_and_off() {
        let home = tempfile::tempdir().unwrap();
        let mut loaded = loaded_in(home.path());
        loaded.config.node.cookie_sync = CookieSyncMode::Sink;
        let sys = FakeSys::default();
        let summary = refresh_cookie_configuration(&loaded, &sys, false).unwrap();
        assert!(summary.actions.iter().any(|a| a.contains("systemd 单元")));
        assert!(sys.exists(&home.path().join(".config/systemd/user").join(UNIT_ABX_WATCH)));

        loaded.config.node.cookie_sync = CookieSyncMode::Off;
        refresh_cookie_configuration(&loaded, &sys, false).unwrap();
        assert!(!sys.exists(&home.path().join(".config/systemd/user").join(UNIT_ABX_WATCH)));
    }

    #[test]
    fn init_dry_run_writes_and_runs_nothing() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let mut opts = node_opts();
        opts.dry_run = true;
        let summary = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(summary.dry_run);
        assert!(sys.get(&loaded.paths.config_path).is_none());
        assert!(sys.commands.borrow().is_empty());
        assert!(!sys.exists(&home.path().join(".config/systemd/user").join(UNIT_ABX_NODE)));
    }

    #[test]
    fn init_hub_defaults_to_hostname_random_token_and_cookie_sink() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { hostname: Some("my-hub".into()), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let opts = InitOptions { role: Some("hub".into()), ..InitOptions::default() };
        run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        let config = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(config.node.id.as_deref(), Some("my-hub"));
        assert_eq!(config.node.network_token.len(), 64);
        assert_eq!(config.node.cookie_sync, CookieSyncMode::Sink);
        assert_eq!(config.node.role, Some(abx_core::config::NodeRole::Hub));
        let node_key = config.node.node_key.expect("hub 应生成 node_key");
        assert_eq!(node_key.len(), 64);
        assert!(sys.exists(&home.path().join(".config/systemd/user").join(UNIT_ABX_HUB)));

        // 重复初始化保留既有 node_key 与 network_token，不重新审批。
        let token = config.node.network_token.clone();
        let reloaded = LoadedConfig {
            config: Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap(),
            ..loaded.clone()
        };
        run_init_with(&reloaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        let again = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(again.node.network_token, token);
        assert_eq!(again.node.node_key.as_deref(), Some(node_key.as_str()));
    }
}
