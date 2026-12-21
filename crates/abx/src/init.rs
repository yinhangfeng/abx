//! `abx init` 与 `abx uninstall` 的编排逻辑：生成配置、agentcookie 二进制、服务单元、
//! LaunchAgent、abw 与 skill 安装，以及对应的撤销。

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::agentcookie::{self, CurlDownloader, Downloader};
use crate::config::LoadedConfig;
use crate::skill::{self, SkillInstallOptions};
use crate::sync::unix_now;
use crate::system::{CommandOutput, System};
use crate::templates::{
    self, DEFAULT_CHROME_DB_REL, LAUNCH_AGENT_FILE, LAUNCH_AGENT_HUB_FILE, LAUNCH_AGENT_HUB_LABEL,
    LAUNCH_AGENT_LABEL, LAUNCH_AGENT_NODE_FILE, LAUNCH_AGENT_NODE_LABEL, LAUNCH_AGENT_SINK_FILE,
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
    /// `node` 角色要加入的 hub 地址。
    pub hub: Option<String>,
    /// 覆盖自动选择的 cookie 同步角色：`source` / `sink` / `off`。
    pub cookie_sync: Option<String>,
    /// cookie source 的转发目标节点 id（默认 `hub`）。
    pub cookie_target: Option<String>,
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
    is_hub: bool,
    dry_run: bool,
    summary: &mut InitSummary,
) -> Result<Option<String>> {
    if is_hub {
        return Ok(None);
    }
    if let Some(key) = current.node_key.clone().filter(|v| !v.trim().is_empty()) {
        return Ok(Some(key));
    }
    if dry_run {
        summary.action("将自动生成节点密钥 node_key（用于向 hub 申请加入）");
        return Ok(None);
    }
    let key = generate_node_token()?;
    summary.action("已自动生成节点密钥 node_key（用于向 hub 申请加入）");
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
        abx_core::config::CookieSyncMode::Source => summary.action(format!(
            "cookie 同步: source（经节点网络转发到 {}:{}）",
            node_cfg.cookie_target,
            abx_core::config::COOKIE_SINK_PORT
        )),
        abx_core::config::CookieSyncMode::Sink => summary.action(format!(
            "cookie 同步: sink（监听 127.0.0.1:{}，仅通过节点网络访问）",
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

    // 2) 安装常驻服务：节点网络 daemon
    install_node_service(is_hub, sys, dry_run, home, summary)?;

    // 3) 清理切换角色后不再使用的旧 cookie 服务（例如 source↔sink 或 cookie_sync=off）
    cleanup_obsolete_cookie_services(sys, dry_run, home, cookie_sync, summary)?;

    // 4) cookie 同步服务（与节点网络共用同一套身份/隧道）
    let shared_secret = templates::agentcookie_shared_secret(&node_cfg.network_token);
    match cookie_sync {
        abx_core::config::CookieSyncMode::Off => {}
        abx_core::config::CookieSyncMode::Source => {
            let agentcookie =
                ensure_agentcookie(loaded, sys, downloader, get_env, dry_run, summary)?;
            install_cookie_source(sys, dry_run, &agentcookie, home, &shared_secret, summary)?;
        }
        abx_core::config::CookieSyncMode::Sink => {
            let agentcookie =
                ensure_agentcookie(loaded, sys, downloader, get_env, dry_run, summary)?;
            install_cookie_sink(sys, dry_run, &agentcookie, home, &shared_secret, summary)?;
        }
    }

    // 4) abw 与 skill
    install_abw_and_skill(loaded, home, sys, dry_run, summary)?;
    if is_hub {
        summary.action(format!(
            "其他节点加入: abx init --as node --hub {}（随后在本机执行 abx hub approve <节点id>）",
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
    let node_key = resolve_node_key(current, is_hub, dry_run, summary)?;
    let listen = resolve_node_listen(opts, current, is_hub);
    abx_core::parse_host_port(&listen)
        .map_err(|err| anyhow!("无效的 --listen 地址 `{listen}`：{err}"))?;
    let advertise = opts.advertise.clone().or_else(|| current.advertise.clone());
    if let Some(addr) = advertise.as_deref().filter(|v| !v.trim().is_empty()) {
        abx_core::parse_host_port(addr)
            .map_err(|err| anyhow!("无效的 --advertise 地址 `{addr}`：{err}"))?;
    }
    let hub = if is_hub {
        None
    } else {
        let hub = opts
            .hub
            .clone()
            .or_else(|| current.hub.clone())
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| anyhow!("init --as node 需要 --hub（或配置 [node].hub）"))?;
        abx_core::parse_host_port(&hub)
            .map_err(|err| anyhow!("无效的 --hub 地址 `{hub}`：{err}"))?;
        Some(hub)
    };
    let cookie_sync = resolve_cookie_mode(opts, is_hub, sys)?;
    let cookie_target = opts
        .cookie_target
        .clone()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| Some(current.cookie_target.clone()).filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "hub".to_string());
    if cookie_sync == abx_core::config::CookieSyncMode::Source {
        if !sys.is_macos() {
            return Err(anyhow!("cookie source 仅支持 macOS（Google Chrome 所在机器）"));
        }
        crate::tunnel::enroll::validate_node_id(&cookie_target)?;
    }
    Ok(abx_core::config::NodeConfig {
        id: Some(id.trim().to_string()),
        listen,
        advertise,
        hub,
        network_token: token.trim().to_string(),
        node_key,
        cookie_sync,
        cookie_target: cookie_target.trim().to_string(),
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

impl ServiceStopOutcome {
    fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }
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

fn install_cookie_source(
    sys: &dyn System,
    dry_run: bool,
    agentcookie_path: &Path,
    home: &Path,
    shared_secret: &str,
    summary: &mut InitSummary,
) -> Result<()> {
    if !sys.is_macos() {
        return Err(anyhow!("cookie source 仅支持 macOS（Google Chrome 所在机器）"));
    }
    let sink_url = format!("http://{}", abx_core::config::COOKIE_FORWARD_LISTEN);
    let source_yaml_path = home.join(".config/agentcookie/source.yaml");
    let existing = sys.read_to_string(&source_yaml_path)?;
    let chrome_db_str = home.join(DEFAULT_CHROME_DB_REL).to_string_lossy().into_owned();
    let (content, changed) =
        templates::merge_source_yaml(existing.as_deref(), &sink_url, &chrome_db_str, shared_secret);
    if changed {
        if let Some(old) = &existing {
            let backup = backup_path(&source_yaml_path, unix_now());
            summary.action(format!("备份已有 source.yaml → {}", backup.display()));
            if !dry_run {
                sys.write_file(&backup, old, 0o600)?;
            }
        }
        summary.action(format!(
            "写入 source.yaml（sink.url={sink_url}，经节点网络转发）: {}",
            source_yaml_path.display()
        ));
        if shared_secret.is_empty() {
            summary.warn("source.yaml 的 security.shared_secret 将在 hub 批准加入后自动写入并启动 cookie source");
        } else {
            summary.action("已从节点网络 token 派生 source.yaml 的 security.shared_secret");
        }
        if !dry_run {
            sys.write_file(&source_yaml_path, &content, 0o600)?;
        }
    } else {
        summary
            .action(format!("source.yaml 已指向节点网络转发入口: {}", source_yaml_path.display()));
    }

    let plist_path = home.join("Library/LaunchAgents").join(LAUNCH_AGENT_FILE);
    let log_path = home.join(".agentcookie/agentcookie-source.log");
    let plist = templates::launch_agent_plist(
        agentcookie_path,
        &log_path,
        &templates::default_path_env(home),
    );
    let plist_existing = sys.read_to_string(&plist_path)?;
    let plist_was_managed =
        plist_existing.as_deref().is_some_and(|text| text.contains(PLIST_MARKER));
    if plist_existing.as_deref() == Some(plist.as_str()) {
        summary.action(format!("LaunchAgent 已是最新: {}", plist_path.display()));
    } else {
        let verb = if dry_run { "将写入 LaunchAgent" } else { "写入 LaunchAgent" };
        summary.action(format!("{verb}: {}", plist_path.display()));
        if !dry_run {
            sys.write_file(&plist_path, &plist, 0o644)?;
        }
    }
    if shared_secret.is_empty() {
        let stop = deactivate_launch_agent(
            LAUNCH_AGENT_LABEL,
            sys,
            dry_run,
            plist_existing.is_some(),
            plist_was_managed,
            summary,
        );
        let written = if dry_run { "将写入" } else { "已写入" };
        let tail = if stop.is_failed() {
            "，但旧服务停止失败，可能仍在运行；本次不启动新服务，等待 hub 批准加入后由 abx node 自动启用"
        } else {
            "但暂不启动（等待 hub 批准加入后由 abx node 自动启用）"
        };
        summary.action(format!("LaunchAgent {written}{tail}: {}", plist_path.display()));
        return Ok(());
    }
    let manual_bootstrap = bootstrap_command_hint(&plist_path, sys);
    if dry_run {
        summary.action(format!("将执行: {manual_bootstrap}"));
    } else {
        activate_launch_agent(LAUNCH_AGENT_LABEL, &plist_path, sys, summary);
    }
    Ok(())
}

fn install_cookie_sink(
    sys: &dyn System,
    dry_run: bool,
    agentcookie_path: &Path,
    home: &Path,
    shared_secret: &str,
    summary: &mut InitSummary,
) -> Result<()> {
    let sink_yaml_path = home.join(".config/agentcookie/sink.yaml");
    let existing = sys.read_to_string(&sink_yaml_path)?;
    let listen_addr = format!("127.0.0.1:{}", abx_core::config::COOKIE_SINK_PORT);
    let (content, changed) =
        templates::merge_sink_yaml(existing.as_deref(), &listen_addr, shared_secret);
    if changed {
        if let Some(old) = &existing {
            let backup = backup_path(&sink_yaml_path, unix_now());
            summary.action(format!("备份已有 sink.yaml → {}", backup.display()));
            if !dry_run {
                sys.write_file(&backup, old, 0o600)?;
            }
        }
        summary.action(format!(
            "写入 sink.yaml（listen={listen_addr}, live_cdp.enabled=false, skip_chrome_sqlite=true）: {}",
            sink_yaml_path.display()
        ));
        if shared_secret.is_empty() {
            summary.warn(
                "sink.yaml 的 security.shared_secret 将在 hub 批准加入后自动写入并启动 cookie sink",
            );
        } else {
            summary.action("已从节点网络 token 派生 sink.yaml 的 security.shared_secret");
        }
        if !dry_run {
            sys.write_file(&sink_yaml_path, &content, 0o600)?;
        }
    } else {
        summary.action(format!("sink.yaml 已包含所需配置: {}", sink_yaml_path.display()));
    }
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
    let abx_exe = sys.current_exe()?;
    install_cookie_sink_services(
        sys,
        dry_run,
        agentcookie_path,
        &abx_exe,
        home,
        shared_secret.is_empty(),
        summary,
    )
}

#[allow(clippy::too_many_arguments)]
fn install_cookie_sink_services(
    sys: &dyn System,
    dry_run: bool,
    agentcookie_path: &Path,
    abx_exe: &Path,
    home: &Path,
    pending_approval: bool,
    summary: &mut InitSummary,
) -> Result<()> {
    if sys.is_macos() {
        let log_dir = home.join(".abx");
        if dry_run {
            summary.action(format!("将确保日志目录存在: {}", log_dir.display()));
        } else if !sys.exists(&log_dir) {
            sys.create_dir_all(&log_dir)?;
            summary.action(format!("创建日志目录: {}", log_dir.display()));
        }
        let path_env = templates::default_path_env(home);
        let services = [
            (
                LAUNCH_AGENT_SINK_LABEL,
                LAUNCH_AGENT_SINK_FILE,
                templates::sink_launch_agent_plist(
                    agentcookie_path,
                    &log_dir.join("abx-sink.log"),
                    &path_env,
                ),
            ),
            (
                LAUNCH_AGENT_WATCH_LABEL,
                LAUNCH_AGENT_WATCH_FILE,
                templates::watch_launch_agent_plist(
                    abx_exe,
                    &log_dir.join("abx-watch.log"),
                    &path_env,
                ),
            ),
        ];
        for (label, file, plist) in services {
            let plist_path = home.join("Library/LaunchAgents").join(file);
            let plist_existing = sys.read_to_string(&plist_path)?;
            let plist_was_managed =
                plist_existing.as_deref().is_some_and(|text| text.contains(PLIST_MARKER));
            if plist_existing.as_deref() == Some(plist.as_str()) {
                summary.action(format!("LaunchAgent 已是最新: {}", plist_path.display()));
            } else {
                let verb = if dry_run { "将写入 LaunchAgent" } else { "写入 LaunchAgent" };
                summary.action(format!("{verb}: {}", plist_path.display()));
                if !dry_run {
                    sys.write_file(&plist_path, &plist, 0o644)?;
                }
            }
            if pending_approval && label == LAUNCH_AGENT_SINK_LABEL {
                let stop = deactivate_launch_agent(
                    label,
                    sys,
                    dry_run,
                    plist_existing.is_some(),
                    plist_was_managed,
                    summary,
                );
                let written = if dry_run { "将写入" } else { "已写入" };
                let tail = if stop.is_failed() {
                    "，但旧服务停止失败，可能仍在运行；本次不启动新服务，等待 hub 批准加入后由 abx node 自动启用"
                } else {
                    "但暂不启动（等待 hub 批准加入后由 abx node 自动启用）"
                };
                summary.action(format!("LaunchAgent {written}{tail}: {}", plist_path.display()));
                continue;
            }
            if dry_run {
                summary.action(format!("将执行: {}", bootstrap_command_hint(&plist_path, sys)));
            } else {
                activate_launch_agent(label, &plist_path, sys, summary);
            }
        }
        return Ok(());
    }

    install_cookie_sink_systemd_units(
        sys,
        dry_run,
        agentcookie_path,
        abx_exe,
        home,
        pending_approval,
        summary,
    )
}

#[allow(clippy::too_many_arguments)]
fn install_cookie_sink_systemd_units(
    sys: &dyn System,
    dry_run: bool,
    agentcookie_path: &Path,
    abx_exe: &Path,
    home: &Path,
    pending_approval: bool,
    summary: &mut InitSummary,
) -> Result<()> {
    let units = templates::systemd_units(
        Some(agentcookie_path),
        abx_exe,
        &templates::default_path_env(home),
    );
    let units_dir = home.join(".config/systemd/user");
    let mut unit_names: Vec<&str> = Vec::new();
    let mut sink_unit_existed = false;
    let mut sink_unit_managed = false;
    for unit in &units {
        unit_names.push(unit.name);
        let path = units_dir.join(unit.name);
        let existing = sys.read_to_string(&path)?;
        if unit.name == UNIT_AGENTCOOKIE_SINK {
            sink_unit_existed = existing.is_some();
            sink_unit_managed =
                existing.as_deref().is_some_and(|text| text.contains(MANAGED_MARKER));
        }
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
    let start_units: Vec<&str> = unit_names
        .iter()
        .copied()
        .filter(|name| !(pending_approval && *name == UNIT_AGENTCOOKIE_SINK))
        .collect();
    let sink_stop = if pending_approval {
        deactivate_systemd_unit(
            UNIT_AGENTCOOKIE_SINK,
            sys,
            dry_run,
            sink_unit_existed,
            sink_unit_managed,
            summary,
        )
    } else {
        ServiceStopOutcome::NotLoaded
    };
    let manual = format!(
        "systemctl --user daemon-reload && systemctl --user enable --now {}",
        start_units.join(" ")
    );
    if dry_run {
        summary.action("将执行: systemctl --user daemon-reload");
        if pending_approval {
            summary.action(format!(
                "将暂不启动 {UNIT_AGENTCOOKIE_SINK}（等待 hub 批准加入后由 abx node 自动启用）"
            ));
        }
        for name in &start_units {
            summary.action(format!("将执行: systemctl --user enable --now {name}"));
        }
        return Ok(());
    }
    activate_systemd_units(&start_units, sys, &manual, summary);
    if pending_approval {
        if sink_stop.is_failed() {
            summary.action(format!(
                "{UNIT_AGENTCOOKIE_SINK} 已安装，但旧服务停止失败，可能仍在运行；本次未启动，等待 hub 批准加入后由 abx node 自动启用"
            ));
        } else {
            summary.action(format!(
                "{UNIT_AGENTCOOKIE_SINK} 已安装但暂不启动（等待 hub 批准加入后由 abx node 自动启用）"
            ));
        }
    }
    summary.warn("systemd user 单元里的 PATH 为通用默认值；如 agent-browser / node 安装在其他目录，请编辑单元中的 Environment=PATH=...");
    Ok(())
}

/// 清理切换 cookie 同步角色后不再需要的旧服务单元 / LaunchAgent（只处理带 abx 托管标记的文件）。
fn cleanup_obsolete_cookie_services(
    sys: &dyn System,
    dry_run: bool,
    home: &Path,
    mode: abx_core::config::CookieSyncMode,
    summary: &mut InitSummary,
) -> Result<()> {
    use abx_core::config::CookieSyncMode;

    if sys.is_macos() {
        let keep_source = mode == CookieSyncMode::Source;
        let keep_sink = mode == CookieSyncMode::Sink;
        for (file, label, keep) in [
            (LAUNCH_AGENT_FILE, LAUNCH_AGENT_LABEL, keep_source),
            (LAUNCH_AGENT_SINK_FILE, LAUNCH_AGENT_SINK_LABEL, keep_sink),
            (LAUNCH_AGENT_WATCH_FILE, LAUNCH_AGENT_WATCH_LABEL, keep_sink),
        ] {
            if keep {
                continue;
            }
            let path = home.join("Library/LaunchAgents").join(file);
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

    let keep_sink = mode == CookieSyncMode::Sink;
    let mut removed_any = false;
    for (unit, keep) in [(UNIT_AGENTCOOKIE_SINK, keep_sink), (UNIT_ABX_WATCH, keep_sink)] {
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
    let target = home.join(".local/bin/abw");
    if sys.exists(&target) {
        summary.action(format!("abw 已存在: {}", target.display()));
        return Ok(());
    }
    let exe = sys.current_exe()?;
    let sibling = exe.with_file_name(if cfg!(windows) { "abw.exe" } else { "abw" });
    if !sys.exists(&sibling) {
        summary.warn(format!(
            "未在同目录找到 abw（{}），跳过安装；请通过 npm 安装 abx-cli 或手动把 abw 放到 ~/.local/bin",
            sibling.display()
        ));
        return Ok(());
    }
    summary.action(format!("安装 abw: {} → {}", sibling.display(), target.display()));
    if !dry_run {
        sys.copy_file(&sibling, &target, 0o755)?;
    }
    Ok(())
}

fn install_skill_report(
    loaded: &LoadedConfig,
    sys: &dyn System,
    dry_run: bool,
    summary: &mut InitSummary,
) {
    let opts = SkillInstallOptions { name: None, force: true, dry_run };
    match skill::install(loaded, &opts, sys) {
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
    for (file, label) in [
        (LAUNCH_AGENT_FILE, LAUNCH_AGENT_LABEL),
        (LAUNCH_AGENT_HUB_FILE, LAUNCH_AGENT_HUB_LABEL),
        (LAUNCH_AGENT_NODE_FILE, LAUNCH_AGENT_NODE_LABEL),
        (LAUNCH_AGENT_SINK_FILE, LAUNCH_AGENT_SINK_LABEL),
        (LAUNCH_AGENT_WATCH_FILE, LAUNCH_AGENT_WATCH_LABEL),
    ] {
        let plist_path = home.join("Library/LaunchAgents").join(file);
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
    match skill::uninstall(loaded, None, dry_run, sys) {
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

fn backup_path(path: &Path, now: i64) -> PathBuf {
    let name =
        path.file_name().map_or_else(|| "backup".to_string(), |n| n.to_string_lossy().into_owned());
    let backup_name = format!("{name}.bak.{now}");
    path.with_file_name(backup_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::CommandOutput;
    use abx_core::config::{Config, DomainRules};
    use abx_core::paths::Paths;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct FakeSys {
        files: RefCell<BTreeMap<PathBuf, String>>,
        dirs: RefCell<BTreeMap<PathBuf, Vec<String>>>,
        created_dirs: RefCell<Vec<PathBuf>>,
        commands: RefCell<Vec<String>>,
        is_macos: bool,
        fail_systemctl: Cell<bool>,
        launchctl_bootstrap_failures: Cell<u32>,
        launchctl_bootout_fail: Cell<bool>,
        launchctl_bootout_not_loaded: Cell<bool>,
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
                    entries.retain(|e| e != &name);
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
            let joined = format!("{program} {}", args.join(" "));
            self.commands.borrow_mut().push(joined);
            let bootstrap_failure =
                if program == "launchctl" && args.first().copied() == Some("bootstrap") {
                    let remaining = self.launchctl_bootstrap_failures.get();
                    if remaining > 0 {
                        self.launchctl_bootstrap_failures.set(remaining - 1);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
            let bootout = program == "launchctl" && args.first().copied() == Some("bootout");
            let bootout_failure = bootout && self.launchctl_bootout_fail.get();
            let bootout_not_loaded = bootout && self.launchctl_bootout_not_loaded.get();
            let failure = bootstrap_failure
                || bootout_failure
                || (program == "systemctl" && self.fail_systemctl.get());
            let stderr = if bootstrap_failure {
                "Bootstrap failed: 5: Input/output error".to_string()
            } else if bootout_failure {
                "Operation not permitted".to_string()
            } else if bootout_not_loaded {
                "3: No such process".to_string()
            } else if failure {
                "Failed to connect to bus".to_string()
            } else {
                String::new()
            };
            let code = if bootstrap_failure {
                5
            } else if bootout_failure {
                1
            } else if bootout_not_loaded {
                3
            } else {
                i32::from(failure)
            };
            Ok(CommandOutput {
                code: Some(code),
                success: !failure && !bootout_not_loaded,
                stdout: String::new(),
                stderr,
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

    fn node_opts() -> InitOptions {
        InitOptions {
            role: Some("node".into()),
            hub: Some("10.66.0.5:7940".into()),
            ..InitOptions::default()
        }
    }

    #[test]
    fn role_parse_accepts_only_hub_and_node() {
        assert_eq!(Role::parse("hub").unwrap(), Role::Hub);
        assert_eq!(Role::parse("node").unwrap(), Role::Node);
        assert!(Role::parse("source").is_err());
        assert!(Role::parse("sink").is_err());
        assert!(Role::parse("sink-only").is_err());
    }

    #[test]
    fn init_node_requires_hub() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let opts = InitOptions { role: Some("node".into()), ..InitOptions::default() };
        let err = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap_err();
        assert!(err.to_string().contains("--hub"), "{err:#}");
    }

    #[test]
    fn init_node_linux_defaults_to_cookie_sink_and_node_service() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { hostname: Some("linux-1".into()), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let summary =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        assert_eq!(summary.role, "node");
        let config = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(config.node.id.as_deref(), Some("linux-1"));
        assert_eq!(config.node.hub.as_deref(), Some("10.66.0.5:7940"));
        assert_eq!(config.node.cookie_sync, abx_core::config::CookieSyncMode::Sink);
        assert_eq!(config.node.cookie_target, "hub");
        assert!(
            config.node.network_token.is_empty(),
            "node 的 network_token 应等 hub 审批后自动写回"
        );
        assert_eq!(config.node.node_key.as_deref().map(str::len), Some(64));
        assert!(config.allowed_target_ports().contains(&abx_core::config::COOKIE_SINK_PORT));

        let sink_yaml = sys.get(&home.path().join(".config/agentcookie/sink.yaml")).unwrap();
        assert!(sink_yaml.contains("addr: \"127.0.0.1:9998\""), "{sink_yaml}");
        assert!(sink_yaml.contains("live_cdp:\n  enabled: false"), "{sink_yaml}");
        assert!(sink_yaml.contains("skip_chrome_sqlite: true"), "{sink_yaml}");
        assert!(sys.get(&home.path().join(".config/agentcookie/source.yaml")).is_none());
        let blocklist = sys.get(&home.path().join(".config/agentcookie/blocklist.yaml")).unwrap();
        assert!(blocklist.contains("policy: blocklist"));

        for unit in [UNIT_AGENTCOOKIE_SINK, UNIT_ABX_WATCH, UNIT_ABX_NODE] {
            let text = sys.get(&home.path().join(".config/systemd/user").join(unit)).unwrap();
            assert!(text.contains(MANAGED_MARKER), "{unit}");
        }
        let commands = sys.commands.borrow().clone();
        assert!(commands.iter().any(|c| c == "systemctl --user daemon-reload"));
        assert_eq!(commands.iter().filter(|c| c.contains("enable --now")).count(), 2);
        assert!(
            !commands.iter().any(|c| c.contains("enable --now agentcookie-sink.service")),
            "未审批前不应启动 agentcookie-sink: {commands:?}"
        );
        assert!(
            !commands.iter().any(|c| c.contains("stop agentcookie-sink.service")),
            "首次安装且没有旧托管单元时不应操作宿主服务: {commands:?}"
        );
        assert!(
            !commands.iter().any(|c| c.contains("disable agentcookie-sink.service")),
            "首次安装且没有旧托管单元时不应操作宿主服务: {commands:?}"
        );
        assert!(commands.iter().any(|c| c.contains("enable --now abx-watch.service")));
        assert!(commands.iter().any(|c| c.contains("enable --now abx-node.service")));
        assert!(
            summary.actions.iter().any(|a| a.contains("agentcookie-sink.service 已安装但暂不启动")),
            "{:?}",
            summary.actions
        );
        // abw / skill 也一并安装
        assert!(sys.exists(&home.path().join(".local/bin/abw")));
        assert!(sys.get(&home.path().join(".agents/skills/agent-browser/SKILL.md")).is_some());

        // 幂等：再次 init 不重复写配置或单元
        sys.commands.borrow_mut().clear();
        let second =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(second.actions.iter().any(|a| a.contains("sink.yaml 已包含所需配置")));
        assert!(second.actions.iter().any(|a| a.contains("systemd 单元已是最新")));
    }

    #[test]
    fn init_node_macos_defaults_to_cookie_source_over_node_network() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        // 已有 source.yaml（含 old sink URL 与 shared_secret）应就地更新 url，保留 secret。
        let source_path = home.path().join(".config/agentcookie/source.yaml");
        sys.seed(
            &source_path,
            "sink:\n  url: \"http://10.37.52.33:9999\"\nsecurity:\n  shared_secret: \"keep-me\"\n",
        );
        // 模拟 alpha.5 已安装的旧 LaunchAgent（带 abx 托管标记），升级时应被停止并禁用。
        let old_plist_path = home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_FILE);
        sys.seed(&old_plist_path, &format!("{PLIST_MARKER}\n<plist>old</plist>\n"));

        let mut opts = node_opts();
        opts.node_id = Some("mac-1".into());
        let summary = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert_eq!(summary.role, "node");
        let config = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(config.node.id.as_deref(), Some("mac-1"));
        assert_eq!(config.node.cookie_sync, abx_core::config::CookieSyncMode::Source);
        assert_eq!(config.node.cookie_target, "hub");

        let source_yaml = sys.get(&source_path).unwrap();
        assert!(source_yaml.contains("url: \"http://127.0.0.1:9999\""), "{source_yaml}");
        assert!(!source_yaml.contains("10.37.52.33"), "{source_yaml}");
        assert!(source_yaml.contains("security:\n  shared_secret: \"\"\n"), "{source_yaml}");
        assert!(
            summary
                .warnings
                .iter()
                .any(|w| w.contains("security.shared_secret")
                    && w.contains("hub 批准加入后自动写入")),
            "{:?}",
            summary.warnings
        );
        assert!(
            sys.list_dir(&home.path().join(".config/agentcookie"))
                .unwrap()
                .iter()
                .any(|n| n.starts_with("source.yaml.bak."))
        );

        // node + source 两个 LaunchAgent
        let node_plist = sys
            .get(&home.path().join("Library/LaunchAgents").join("com.yinhangfeng.abx-node.plist"));
        assert!(node_plist.is_some());
        let plist_path = home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_FILE);
        let plist = sys.get(&plist_path).unwrap();
        assert!(plist.contains("<string>--skip-local-storage</string>"));
        assert!(plist.contains("agentcookie-v1.11.0"));
        assert!(sys.get(&home.path().join(".config/agentcookie/sink.yaml")).is_none());
        let commands = sys.commands.borrow().clone();
        assert!(
            commands.iter().any(|c| c.starts_with("launchctl bootstrap gui/501 ")),
            "{commands:?}"
        );
        assert!(
            commands
                .iter()
                .any(|c| c == "launchctl bootout gui/501/com.yinhangfeng.agentcookie-source"),
            "未审批前应卸载可能残留的旧 agentcookie-source: {commands:?}"
        );
        assert!(
            commands
                .iter()
                .any(|c| c == "launchctl disable gui/501/com.yinhangfeng.agentcookie-source"),
            "未审批前应持久化禁用旧 agentcookie-source，避免重启后自动拉起: {commands:?}"
        );
        assert!(
            !commands
                .iter()
                .any(|c| c.starts_with("launchctl bootstrap gui/501 ")
                    && c.contains(LAUNCH_AGENT_FILE)),
            "未审批前不应启动 agentcookie-source: {commands:?}"
        );
        assert!(
            summary.actions.iter().any(|a| a.contains("暂不启动") && a.contains("hub 批准加入后")),
            "{:?}",
            summary.actions
        );
        assert!(summary.warnings.iter().any(|w| w.contains("chrome://inspect/#remote-debugging")));
    }

    #[test]
    fn init_node_macos_sink_pending_stops_old_sink_without_starting_it() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let mut opts = node_opts();
        opts.node_id = Some("mac-sink".into());
        opts.cookie_sync = Some("sink".into());
        let old_sink_plist = home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_SINK_FILE);
        sys.seed(&old_sink_plist, &format!("{PLIST_MARKER}\n<plist>old</plist>\n"));
        let summary = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        let sink_plist = home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_SINK_FILE);
        assert!(sys.get(&sink_plist).is_some());
        let commands = sys.commands.borrow().clone();
        assert!(
            commands.iter().any(|c| c == "launchctl bootout gui/501/com.yinhangfeng.abx-sink"),
            "{commands:?}"
        );
        assert!(
            commands.iter().any(|c| c == "launchctl disable gui/501/com.yinhangfeng.abx-sink"),
            "{commands:?}"
        );
        assert!(
            !commands.iter().any(|c| c.starts_with("launchctl bootstrap gui/501 ")
                && c.contains(LAUNCH_AGENT_SINK_FILE)),
            "未审批前不应启动 cookie sink: {commands:?}"
        );
        assert!(
            summary.actions.iter().any(|a| a.contains("暂不启动") && a.contains("hub 批准加入后")),
            "{:?}",
            summary.actions
        );
    }

    #[test]
    fn init_macos_dry_run_pending_does_not_bootout_or_disable() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let old_plist = home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_FILE);
        sys.seed(&old_plist, &format!("{PLIST_MARKER}\n<plist>old</plist>\n"));
        let mut opts = node_opts();
        opts.dry_run = true;
        let before = sys.files.borrow().clone();
        let summary = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(
            sys.commands.borrow().is_empty(),
            "dry-run 不应执行 launchctl: {:?}",
            sys.commands.borrow()
        );
        assert_eq!(*sys.files.borrow(), before, "dry-run 不应写任何文件");
        assert!(
            summary.actions.iter().any(|a| a.contains("将停止并禁用可能残留的旧")),
            "{:?}",
            summary.actions
        );
    }

    #[test]
    fn init_macos_pending_stop_failure_is_reported() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys {
            is_macos: true,
            uid: Some(501),
            launchctl_bootout_fail: Cell::new(true),
            ..FakeSys::default()
        };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let old_plist = home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_FILE);
        sys.seed(&old_plist, &format!("{PLIST_MARKER}\n<plist>old</plist>\n"));
        let summary =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(
            summary
                .warnings
                .iter()
                .any(|w| w.contains("停止旧 com.yinhangfeng.agentcookie-source 失败")
                    && w.contains("launchctl bootout")),
            "{:?}",
            summary.warnings
        );
        assert!(
            summary.actions.iter().any(|a| a.contains("旧服务停止失败")),
            "{:?}",
            summary.actions
        );
        assert!(
            !summary.actions.iter().any(|a| a.contains("已停止并禁用旧")),
            "{:?}",
            summary.actions
        );
    }

    #[test]
    fn init_macos_pending_skips_unmanaged_launch_agent() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let old_plist = home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_FILE);
        sys.seed(&old_plist, "<plist>user-owned</plist>\n");
        let summary =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        let commands = sys.commands.borrow().clone();
        assert!(
            !commands
                .iter()
                .any(|c| c == "launchctl bootout gui/501/com.yinhangfeng.agentcookie-source"),
            "不应停止非 abx 管理的同名服务: {commands:?}"
        );
        assert!(
            summary.warnings.iter().any(|w| w.contains("非 abx 管理")),
            "{:?}",
            summary.warnings
        );
    }

    #[test]
    fn init_linux_pending_stops_existing_managed_sink_and_handles_failure() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let sink_unit = home.path().join(".config/systemd/user").join(UNIT_AGENTCOOKIE_SINK);
        sys.seed(&sink_unit, &format!("{MANAGED_MARKER}\n[Unit]\nDescription=old\n"));
        let summary =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        let commands = sys.commands.borrow().clone();
        assert!(
            commands.iter().any(|c| c == "systemctl --user stop agentcookie-sink.service"),
            "{commands:?}"
        );
        assert!(
            commands.iter().any(|c| c == "systemctl --user disable agentcookie-sink.service"),
            "{commands:?}"
        );
        assert!(
            summary.actions.iter().any(|a| a.contains("已停止并禁用旧 agentcookie-sink.service")),
            "{:?}",
            summary.actions
        );

        let home2 = tempfile::tempdir().unwrap();
        let loaded2 = loaded_in(home2.path());
        let sys2 = FakeSys { fail_systemctl: Cell::new(true), ..FakeSys::default() };
        seed_agentcookie(&loaded2, &sys2);
        seed_abw(&sys2);
        let sink_unit2 = home2.path().join(".config/systemd/user").join(UNIT_AGENTCOOKIE_SINK);
        sys2.seed(&sink_unit2, &format!("{MANAGED_MARKER}\n[Unit]\nDescription=old\n"));
        let summary2 =
            run_init_with(&loaded2, &node_opts(), &sys2, &NoopDownloader, &|_| None).unwrap();
        assert!(
            summary2
                .warnings
                .iter()
                .any(|w| w.contains("agentcookie-sink.service 失败") && w.contains("请手工执行")),
            "{:?}",
            summary2.warnings
        );
        assert!(
            summary2.actions.iter().any(|a| a.contains("旧服务停止失败")),
            "{:?}",
            summary2.actions
        );
    }

    #[test]
    fn init_linux_pending_skips_unmanaged_sink_unit() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let sink_unit = home.path().join(".config/systemd/user").join(UNIT_AGENTCOOKIE_SINK);
        sys.seed(&sink_unit, "[Unit]\nDescription=user-owned\n");
        let summary =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        let commands = sys.commands.borrow().clone();
        assert!(
            !commands.iter().any(|c| c == "systemctl --user stop agentcookie-sink.service"),
            "不应停止非 abx 管理的同名服务: {commands:?}"
        );
        assert!(
            summary.warnings.iter().any(|w| w.contains("非 abx 管理")),
            "{:?}",
            summary.warnings
        );
    }

    #[test]
    fn init_cookie_off_removes_obsolete_managed_services() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        let mut off_opts = node_opts();
        off_opts.cookie_sync = Some("off".into());
        let summary = run_init_with(&loaded, &off_opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(!home.path().join(".config/systemd/user/agentcookie-sink.service").is_file());
        assert!(!home.path().join(".config/systemd/user/abx-watch.service").exists());
        assert!(
            summary.actions.iter().any(|a| a.contains("删除不再需要的 systemd 单元")),
            "{:?}",
            summary.actions
        );
    }

    #[test]
    fn init_macos_switching_source_to_sink_cleans_old_plist() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let mut source_opts = node_opts();
        source_opts.node_id = Some("mac-1".into());
        run_init_with(&loaded, &source_opts, &sys, &NoopDownloader, &|_| None).unwrap();
        let source_plist = home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_FILE);
        assert!(sys.exists(&source_plist));
        let mut sink_opts = node_opts();
        sink_opts.node_id = Some("mac-1".into());
        sink_opts.cookie_sync = Some("sink".into());
        let summary = run_init_with(&loaded, &sink_opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(!sys.exists(&source_plist));
        assert!(sys.exists(&home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_SINK_FILE)));
        let commands = sys.commands.borrow().clone();
        assert!(
            commands
                .iter()
                .any(|c| c == "launchctl bootout gui/501/com.yinhangfeng.agentcookie-source"),
            "{commands:?}"
        );
        assert!(
            summary.actions.iter().any(|a| a.contains("删除不再需要的 LaunchAgent")),
            "{:?}",
            summary.actions
        );
    }

    #[test]
    fn init_switching_hub_to_node_removes_obsolete_managed_unit() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { hostname: Some("box".into()), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let hub_opts = InitOptions {
            role: Some("hub".into()),
            node_id: Some("hub-box".into()),
            ..InitOptions::default()
        };
        run_init_with(&loaded, &hub_opts, &sys, &NoopDownloader, &|_| None).unwrap();
        let hub_unit = home.path().join(".config/systemd/user/abx-hub.service");
        let node_unit = home.path().join(".config/systemd/user/abx-node.service");
        assert!(sys.exists(&hub_unit));
        let summary =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(!sys.exists(&hub_unit));
        assert!(sys.exists(&node_unit));
        assert!(
            summary.actions.iter().any(|a| a.contains("删除不再需要的 systemd 单元")),
            "{:?}",
            summary.actions
        );
    }

    #[test]
    fn init_node_macos_source_retries_launchctl_bootstrap_after_bootout_race() {
        let home = tempfile::tempdir().unwrap();
        let mut loaded = loaded_in(home.path());
        loaded.config.node.network_token = "tok-approved".to_string();
        let sys = FakeSys {
            is_macos: true,
            uid: Some(501),
            launchctl_bootstrap_failures: Cell::new(1),
            ..FakeSys::default()
        };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let summary =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        let commands = sys.commands.borrow().clone();
        let bootstraps =
            commands.iter().filter(|c| c.starts_with("launchctl bootstrap gui/501 ")).count();
        assert_eq!(bootstraps, 3, "{commands:?}");
        assert!(
            summary.actions.iter().any(|a| a.contains("已启动 com.yinhangfeng.agentcookie-source")),
            "{:?}",
            summary.actions
        );
        assert!(
            !summary.warnings.iter().any(|w| w.contains("launchctl bootstrap 失败")),
            "{:?}",
            summary.warnings
        );
    }

    #[test]
    fn init_node_macos_supports_cookie_target_override() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let mut opts = node_opts();
        opts.cookie_sync = Some("source".into());
        opts.cookie_target = Some("linux-sink".into());
        run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        let config = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(config.node.cookie_sync, abx_core::config::CookieSyncMode::Source);
        assert_eq!(config.node.cookie_target, "linux-sink");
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
        let before = sys.files.borrow().clone();
        let summary = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(
            summary.actions.iter().any(|a| a.contains("将执行: systemctl --user daemon-reload"))
        );
        assert_eq!(*sys.files.borrow(), before, "dry-run 不应写任何文件");
        assert!(sys.commands.borrow().is_empty(), "dry-run 不应执行命令");
    }

    #[test]
    fn init_sink_reports_manual_command_when_systemctl_fails() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { fail_systemctl: Cell::new(true), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let summary =
            run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(
            summary
                .warnings
                .iter()
                .any(|w| w.contains("systemctl --user daemon-reload") && w.contains("请手工执行")),
            "{:?}",
            summary.warnings
        );
    }

    #[test]
    fn init_sink_merges_existing_sink_yaml_and_backs_up() {
        let home = tempfile::tempdir().unwrap();
        let mut loaded = loaded_in(home.path());
        loaded.config.node.network_token = "existing-token".to_string();
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let sink_path = home.path().join(".config/agentcookie/sink.yaml");
        sys.seed(
            &sink_path,
            "listen:\n  addr: \"0.0.0.0:9998\"\nshared_secret: \"legacy\"\nsecurity:\n  shared_secret: \"old\"\n",
        );
        let _ = run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        let merged = sys.get(&sink_path).unwrap();
        let derived = templates::agentcookie_shared_secret("existing-token");
        assert!(merged.contains(&format!("security:\n  shared_secret: \"{derived}\"")), "{merged}");
        assert!(!merged.contains("\"old\""), "{merged}");
        assert!(merged.contains("addr: \"127.0.0.1:9998\""), "{merged}");
        assert!(!merged.contains("0.0.0.0:9998"), "{merged}");
        assert!(merged.contains("skip_chrome_sqlite: true"));
        assert!(merged.contains("live_cdp:"));
        let backups: Vec<String> = sys.list_dir(&home.path().join(".config/agentcookie")).unwrap();
        assert!(backups.iter().any(|n| n.starts_with("sink.yaml.bak.")), "{backups:?}");
    }

    #[test]
    fn init_hub_defaults_to_hostname_random_token_and_cookie_sink() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys =
            FakeSys { hostname: Some("Yinhf's MacBook-Pro.local".into()), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let opts = InitOptions { role: Some("hub".into()), ..InitOptions::default() };
        let summary = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        let config = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(config.node.id.as_deref(), Some("Yinhf-s-MacBook-Pro.local"));
        assert_eq!(config.node.listen, "0.0.0.0:7940");
        assert_eq!(config.node.network_token.len(), 64);
        assert!(config.node.network_token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(config.node.cookie_sync, abx_core::config::CookieSyncMode::Sink);
        assert!(config.node.node_key.is_none(), "hub 不需要 node_key");
        // 不再向终端打印 token，也不要求节点手工携带 token。
        assert!(!summary.actions.iter().any(|a| a.contains(&config.node.network_token)));
        let sink_yaml = sys.get(&home.path().join(".config/agentcookie/sink.yaml")).unwrap();
        let derived = templates::agentcookie_shared_secret(&config.node.network_token);
        assert!(
            sink_yaml.contains(&format!("security:\n  shared_secret: \"{derived}\"")),
            "{sink_yaml}"
        );
        assert!(
            summary
                .actions
                .iter()
                .any(|a| a.contains("abx init --as node --hub") && a.contains("abx hub approve")),
            "{:?}",
            summary.actions
        );
    }

    #[test]
    fn init_hub_dry_run_does_not_generate_token_or_write_files() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { hostname: Some("hub-host".into()), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let opts =
            InitOptions { role: Some("hub".into()), dry_run: true, ..InitOptions::default() };
        let summary = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert!(summary.dry_run);
        assert!(sys.get(&loaded.paths.config_path).is_none());
        assert!(
            summary.actions.iter().any(|a| a.contains("hub 将自动生成 32 字节随机网络 token")),
            "{:?}",
            summary.actions
        );
    }

    #[test]
    fn init_node_uses_hostname_id_and_generates_node_key_without_token() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { hostname: Some("my-linux".into()), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        let config = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(config.node.id.as_deref(), Some("my-linux"));
        assert_eq!(config.node.listen, "127.0.0.1:7940");
        assert!(config.node.network_token.is_empty(), "新节点不应要求手工 token");
        let key = config.node.node_key.as_deref().unwrap_or_default();
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn init_hub_clears_stale_node_key_and_upstream_hub() {
        let home = tempfile::tempdir().unwrap();
        let mut loaded = loaded_in(home.path());
        loaded.config.node.network_token = "old-token".into();
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        sys.seed(
            &loaded.paths.config_path,
            "[watch]\ninterval_ms = 4000\n\n[node]\nid = \"old\"\nhub = \"10.0.0.1:7940\"\nnetwork_token = \"old-token\"\nnode_key = \"deadbeef\"\n",
        );
        let opts = InitOptions {
            role: Some("hub".into()),
            node_id: Some("hub-1".into()),
            ..InitOptions::default()
        };
        run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        let hub_cfg = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(hub_cfg.watch.interval_ms, 4000);
        assert_eq!(hub_cfg.node.id.as_deref(), Some("hub-1"));
        assert!(hub_cfg.node.hub.is_none(), "hub 角色不应保留上游 hub");
        assert!(hub_cfg.node.node_key.is_none(), "hub 角色不应保留 node_key");
        assert_eq!(hub_cfg.node.network_token, "old-token", "hub 重跑应保留已有 token");
    }

    #[test]
    fn uninstall_removes_managed_files_and_restores_skill_backup() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        seed_abw(&sys);
        let skill_path = home.path().join(".agents/skills/agent-browser/SKILL.md");
        sys.seed(&skill_path.with_file_name("SKILL.md.bak.1"), "OLD OFFICIAL SKILL");
        let user_cfg = home.path().join(".config/agentcookie/custom.yaml");
        sys.seed(&user_cfg, "mine: true\n");
        let _ = run_init_with(&loaded, &node_opts(), &sys, &NoopDownloader, &|_| None).unwrap();
        sys.commands.borrow_mut().clear();

        let summary = run_uninstall(&loaded, false, &sys).unwrap();
        assert_eq!(summary.role, "uninstall");
        for unit in [UNIT_AGENTCOOKIE_SINK, UNIT_ABX_WATCH, UNIT_ABX_NODE] {
            assert!(
                sys.get(&home.path().join(".config/systemd/user").join(unit)).is_none(),
                "{unit} 应被删除"
            );
        }
        assert!(sys.get(&loaded.paths.config_path).is_none());
        assert!(sys.get(&home.path().join(".config/agentcookie/sink.yaml")).is_none());
        assert_eq!(sys.get(&skill_path).as_deref(), Some("OLD OFFICIAL SKILL"));
        assert!(sys.exists(&user_cfg));
        assert!(sys.exists(&agentcookie::managed_binary_path(&loaded.paths)));
        let commands = sys.commands.borrow().clone();
        assert!(commands.iter().any(|c| c.starts_with("systemctl --user disable --now")));

        let sys2 = FakeSys { uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys2);
        seed_abw(&sys2);
        let _ = run_init_with(&loaded, &node_opts(), &sys2, &NoopDownloader, &|_| None).unwrap();
        let dry = run_uninstall(&loaded, true, &sys2).unwrap();
        assert!(dry.dry_run);
        assert!(sys2.exists(&home.path().join(".config/systemd/user").join(UNIT_ABX_WATCH)));
    }

    #[test]
    fn uninstall_keeps_non_managed_unit_files() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        let unit = home.path().join(".config/systemd/user").join(UNIT_ABX_WATCH);
        sys.seed(&unit, "[Unit]\nDescription=user unit\n");
        let summary = run_uninstall(&loaded, false, &sys).unwrap();
        assert!(sys.exists(&unit));
        assert!(summary.actions.iter().any(|a| a.contains("保留非 abx 管理的单元")));
    }

    #[test]
    fn refresh_cookie_secret_updates_sink_yaml_backup_and_restarts_service() {
        let home = tempfile::tempdir().unwrap();
        let sys = FakeSys::default();
        let config_path = home.path().join(".config/abx/config.toml");
        let sink_path = home.path().join(".config/agentcookie/sink.yaml");
        sys.seed(&config_path, "[node]\nnetwork_token = \"tok-new\"\ncookie_sync = \"sink\"\n");
        sys.seed(
            &sink_path,
            "listen:\n  addr: \"127.0.0.1:9998\"\nsecurity:\n  shared_secret: \"old\"\n",
        );

        let changed =
            crate::cookie_sync::refresh_with_system(home.path(), &config_path, "tok-new", &sys)
                .unwrap();
        assert!(changed);
        let derived = templates::agentcookie_shared_secret("tok-new");
        let updated = sys.get(&sink_path).unwrap();
        assert!(updated.contains(&format!("shared_secret: \"{derived}\"")), "{updated}");
        assert!(
            sys.list_dir(&home.path().join(".config/agentcookie"))
                .unwrap()
                .iter()
                .any(|n| n.starts_with("sink.yaml.bak."))
        );
        let commands = sys.commands.borrow().clone();
        assert!(
            commands.iter().any(|c| c == "systemctl --user enable agentcookie-sink.service"),
            "{commands:?}"
        );
        assert!(
            commands.iter().any(|c| c == "systemctl --user restart agentcookie-sink.service"),
            "{commands:?}"
        );

        sys.commands.borrow_mut().clear();
        let again =
            crate::cookie_sync::refresh_with_system(home.path(), &config_path, "tok-new", &sys)
                .unwrap();
        assert!(!again);
        assert!(sys.commands.borrow().is_empty());
    }

    #[test]
    fn refresh_cookie_secret_updates_source_yaml_and_restarts_launch_agent() {
        let home = tempfile::tempdir().unwrap();
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        let config_path = home.path().join(".config/abx/config.toml");
        let source_path = home.path().join(".config/agentcookie/source.yaml");
        sys.seed(&config_path, "[node]\nnetwork_token = \"tok-mac\"\ncookie_sync = \"source\"\n");
        sys.seed(
            &source_path,
            "sink:\n  url: \"http://old:9999\"\nsecurity:\n  shared_secret: \"old\"\n",
        );
        let changed =
            crate::cookie_sync::refresh_with_system(home.path(), &config_path, "tok-mac", &sys)
                .unwrap();
        assert!(changed);
        let derived = templates::agentcookie_shared_secret("tok-mac");
        let updated = sys.get(&source_path).unwrap();
        assert!(updated.contains("url: \"http://127.0.0.1:9999\""), "{updated}");
        assert!(updated.contains(&format!("shared_secret: \"{derived}\"")), "{updated}");
        let commands = sys.commands.borrow().clone();
        assert!(
            commands
                .iter()
                .any(|c| c == "launchctl bootout gui/501/com.yinhangfeng.agentcookie-source"),
            "{commands:?}"
        );
        assert!(
            commands.iter().any(|c| c.starts_with("launchctl bootstrap gui/501 ")),
            "{commands:?}"
        );
    }

    #[test]
    fn refresh_rejects_source_mode_on_non_macos() {
        let home = tempfile::tempdir().unwrap();
        let sys = FakeSys::default();
        let config_path = home.path().join(".config/abx/config.toml");
        sys.seed(&config_path, "[node]\nnetwork_token = \"tok\"\ncookie_sync = \"source\"\n");
        let err = crate::cookie_sync::refresh_with_system(home.path(), &config_path, "tok", &sys)
            .unwrap_err();
        assert!(err.to_string().contains("仅支持 macOS"), "{err:#}");
        assert!(sys.commands.borrow().is_empty());
    }

    #[test]
    fn refresh_cookie_off_cleans_managed_services() {
        let home = tempfile::tempdir().unwrap();
        let sys = FakeSys::default();
        let config_path = home.path().join(".config/abx/config.toml");
        sys.seed(&config_path, "[node]\nnetwork_token = \"tok\"\ncookie_sync = \"off\"\n");
        let sink_unit = home.path().join(".config/systemd/user").join(UNIT_AGENTCOOKIE_SINK);
        sys.seed(&sink_unit, &format!("{MANAGED_MARKER}\n[Unit]\nDescription=old\n"));
        let changed =
            crate::cookie_sync::refresh_with_system(home.path(), &config_path, "tok", &sys)
                .unwrap();
        assert!(!changed);
        assert!(!sys.exists(&sink_unit));
        let commands = sys.commands.borrow().clone();
        assert!(commands.iter().any(|c| c == "systemctl --user stop agentcookie-sink.service"));
        assert!(commands.iter().any(|c| c == "systemctl --user disable agentcookie-sink.service"));
    }

    #[test]
    fn refresh_cookie_backups_do_not_overwrite_within_same_second() {
        let home = tempfile::tempdir().unwrap();
        let sys = FakeSys::default();
        let config_path = home.path().join(".config/abx/config.toml");
        let sink_path = home.path().join(".config/agentcookie/sink.yaml");
        sys.seed(&config_path, "[node]\nnetwork_token = \"tok1\"\ncookie_sync = \"sink\"\n");
        sys.seed(
            &sink_path,
            "listen:\n  addr: \"127.0.0.1:9998\"\nsecurity:\n  shared_secret: \"old\"\n",
        );
        crate::cookie_sync::refresh_with_system(home.path(), &config_path, "tok1", &sys).unwrap();
        sys.seed(&config_path, "[node]\nnetwork_token = \"tok2\"\ncookie_sync = \"sink\"\n");
        crate::cookie_sync::refresh_with_system(home.path(), &config_path, "tok2", &sys).unwrap();
        let backups: Vec<String> = sys
            .list_dir(&home.path().join(".config/agentcookie"))
            .unwrap()
            .into_iter()
            .filter(|name| name.starts_with("sink.yaml.bak."))
            .collect();
        assert!(backups.len() >= 2, "同一秒内的备份不应互相覆盖: {backups:?}");
    }

    #[test]
    fn init_rejects_invalid_cookie_sync_role() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        let mut opts = node_opts();
        opts.cookie_sync = Some("bogus".into());
        let err = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap_err();
        assert!(err.to_string().contains("无效的 cookie 同步角色"), "{err:#}");
    }
}
