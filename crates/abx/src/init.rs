//! `abx init` 与 `abx uninstall` 的编排逻辑：生成配置、agentcookie 二进制、服务单元、
//! LaunchAgent、abw 与 skill 安装，以及对应的撤销。

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::agentcookie::{self, CurlDownloader, Downloader};
use crate::config::LoadedConfig;
use crate::skill::{self, SkillInstallOptions};
use crate::sync::unix_now;
use crate::system::System;
use crate::templates::{
    self, DEFAULT_CHROME_DB_REL, LAUNCH_AGENT_FILE, LAUNCH_AGENT_HUB_FILE, LAUNCH_AGENT_HUB_LABEL,
    LAUNCH_AGENT_LABEL, LAUNCH_AGENT_NODE_FILE, LAUNCH_AGENT_NODE_LABEL, MANAGED_MARKER,
    PLIST_MARKER, SourceYamlDecision, UNIT_ABX_HUB, UNIT_ABX_NODE, UNIT_ABX_RELAY, UNIT_ABX_WATCH,
    UNIT_AGENTCOOKIE_SINK,
};

/// `abx init --as` 支持的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// macOS：`agentcookie source` + `LaunchAgent` + `skill` + `abw`。
    Source,
    /// Linux：`agentcookie sink` + `relay` + `watch` 的 `systemd` user 单元。
    Sink,
    /// Linux：只装 relay + watch（sink 已在别处运行）。
    SinkOnly,
    /// 只装配置、abw 与 skill，不配置 sink/source 服务。
    Runner,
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
            "source" => Ok(Self::Source),
            "sink" => Ok(Self::Sink),
            "sink-only" => Ok(Self::SinkOnly),
            "runner" => Ok(Self::Runner),
            "hub" => Ok(Self::Hub),
            "node" => Ok(Self::Node),
            other => Err(anyhow!(
                "无效的 --as 角色 `{other}`（可选：source、sink、sink-only、runner、hub、node）"
            )),
        }
    }

    /// 角色的稳定字符串。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Sink => "sink",
            Self::SinkOnly => "sink-only",
            Self::Runner => "runner",
            Self::Hub => "hub",
            Self::Node => "node",
        }
    }

    /// 按 OS 自动推断角色：macOS → source，其余 → sink。
    #[must_use]
    pub fn detect(is_macos: bool) -> Self {
        if is_macos { Self::Source } else { Self::Sink }
    }
}

/// `abx init` 的选项。
#[derive(Debug, Clone, Default)]
pub struct InitOptions {
    /// 显式角色（`None` 按 OS 推断）。
    pub role: Option<String>,
    /// 只打印将要执行的动作。
    pub dry_run: bool,
    /// macOS source 的 `sink.url`（生成 source.yaml 用）。
    pub sink_url: Option<String>,
    /// `hub` / `node` 角色的节点 id。
    pub node_id: Option<String>,
    /// `hub` / `node` 角色的监听地址。
    pub listen: Option<String>,
    /// `hub` / `node` 角色的直连公告地址。
    pub advertise: Option<String>,
    /// `node` 角色要加入的 hub 地址。
    pub hub: Option<String>,
    /// 节点网络共享 token。
    pub token: Option<String>,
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
        None => Role::detect(sys.is_macos()),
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

    // 2) 节点网络角色（hub / node）：不依赖 agentcookie，只安装配置、服务、abw 与 skill
    if matches!(role, Role::Hub | Role::Node) {
        init_node_network(loaded, opts, role == Role::Hub, sys, dry_run, home, &mut summary)?;
        return Ok(summary);
    }

    // 3) 托管 agentcookie 二进制（runner 不需要）
    let agentcookie_path = if role == Role::Runner {
        None
    } else {
        Some(ensure_agentcookie(loaded, sys, downloader, get_env, dry_run, &mut summary)?)
    };

    match role {
        Role::Source => {
            init_source(
                loaded,
                opts,
                sys,
                dry_run,
                agentcookie_path.as_deref(),
                home,
                &mut summary,
            )?;
        }
        Role::Sink | Role::SinkOnly => {
            init_sink(loaded, role, sys, dry_run, agentcookie_path.as_deref(), home, &mut summary)?;
        }
        Role::Runner => {
            summary.action("runner 角色：仅安装配置、abw 与 skill；不配置 sink/source 服务");
            install_abw_and_skill(loaded, home, sys, dry_run, &mut summary)?;
        }
        Role::Hub | Role::Node => {}
    }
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
    opts: &InitOptions,
    current: &abx_core::config::NodeConfig,
    is_hub: bool,
    dry_run: bool,
    summary: &mut InitSummary,
) -> Result<String> {
    if let Some(token) =
        opts.token.clone().or_else(|| Some(current.token.clone()).filter(|v| !v.trim().is_empty()))
    {
        return Ok(token);
    }
    if !is_hub {
        if dry_run {
            summary.action("node 使用 node_key 自动向 hub 申请加入，无需手工提供 token");
        }
        return Ok(String::new());
    }
    if dry_run {
        summary.action("未指定 --token，将自动生成 32 字节随机共享 token");
        return Ok(String::new());
    }
    let token = generate_node_token()?;
    summary.action(format!("已自动生成共享 token: {token}"));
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

fn init_node_network(
    loaded: &LoadedConfig,
    opts: &InitOptions,
    is_hub: bool,
    sys: &dyn System,
    dry_run: bool,
    home: &Path,
    summary: &mut InitSummary,
) -> Result<()> {
    let current = &loaded.config.node;
    let id = resolve_node_id(opts, current, is_hub, sys, summary);
    let token = resolve_node_token(opts, current, is_hub, dry_run, summary)?;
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
        // hub 角色不保留旧的上游 hub 配置，避免误配成"hub 连 hub"。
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
    let node_cfg = abx_core::config::NodeConfig {
        id: Some(id.trim().to_string()),
        listen,
        advertise,
        hub,
        token: token.trim().to_string(),
        node_key,
        allowed_ports: current.allowed_ports.clone(),
    };
    summary.action(format!(
        "节点 {} 配置: id={}, listen={}",
        if is_hub { "hub" } else { "node" },
        id.trim(),
        node_cfg.listen
    ));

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

    // 2) 安装常驻服务
    install_node_service(is_hub, sys, dry_run, home, summary)?;

    // 3) abw 与 skill
    install_abw_and_skill(loaded, home, sys, dry_run, summary)?;
    if is_hub {
        summary.action(format!(
            "其他节点加入: abx init --as node --hub {}（随后在本机执行 abx hub approve <节点id>）",
            node_join_hint(&node_cfg)
        ));
    }
    summary.warn(format!(
        "节点已配置为运行 `abx {}`；如需同时在该机器同步 cookie，可再执行 abx init --as source/sink",
        if is_hub { "hub" } else { "node" }
    ));
    summary.warn(
        "如需用 abw --node 连接其他节点 Chrome，请确认目标 Chrome 已开启远程调试端口（默认 9222）",
    );
    Ok(())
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

fn install_node_service(
    is_hub: bool,
    sys: &dyn System,
    dry_run: bool,
    home: &Path,
    summary: &mut InitSummary,
) -> Result<()> {
    let abx_exe = sys.current_exe()?;
    if sys.is_macos() {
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

fn init_source(
    loaded: &LoadedConfig,
    opts: &InitOptions,
    sys: &dyn System,
    dry_run: bool,
    agentcookie_path: Option<&Path>,
    home: &Path,
    summary: &mut InitSummary,
) -> Result<()> {
    // source.yaml（不覆盖已有配置；缺 --sink-url 时跳过）
    let source_yaml_path = home.join(".config/agentcookie/source.yaml");
    let existing = sys.read_to_string(&source_yaml_path)?;
    let chrome_db = home.join(DEFAULT_CHROME_DB_REL);
    let chrome_db_str = chrome_db.to_string_lossy().into_owned();
    match templates::decide_source_yaml(
        existing.as_deref(),
        opts.sink_url.as_deref(),
        &chrome_db_str,
    ) {
        SourceYamlDecision::KeepExisting => {
            summary.action(format!("保留已有 source.yaml: {}", source_yaml_path.display()));
        }
        SourceYamlDecision::SkipMissingSinkUrl => {
            summary.warn(format!(
                "未提供 --sink-url 且没有现有 {}；已跳过 source.yaml 写入（示例：abx init --as source --sink-url http://<sink-ip>:9999）",
                source_yaml_path.display()
            ));
        }
        SourceYamlDecision::Write { content, backup_existing } => {
            if backup_existing && let Some(old) = &existing {
                let backup = backup_path(&source_yaml_path, unix_now());
                summary.action(format!("备份已有 source.yaml → {}", backup.display()));
                if !dry_run {
                    sys.write_file(&backup, old, 0o600)?;
                }
            }
            summary.action(format!("写入 source.yaml: {}", source_yaml_path.display()));
            summary.warn(
                "请检查 source.yaml 中的 chrome.db_path 与 security.shared_secret（与 sink 配对）",
            );
            if !dry_run {
                sys.write_file(&source_yaml_path, &content, 0o600)?;
            }
        }
    }

    // LaunchAgent plist
    let plist_path = home.join("Library/LaunchAgents").join(LAUNCH_AGENT_FILE);
    let log_path = home.join(".agentcookie/agentcookie-source.log");
    let bin_path = agentcookie_path
        .map_or_else(|| agentcookie::managed_binary_path(&loaded.paths), Path::to_path_buf);
    let plist =
        templates::launch_agent_plist(&bin_path, &log_path, &templates::default_path_env(home));
    let plist_existing = sys.read_to_string(&plist_path)?;
    if plist_existing.as_deref() == Some(plist.as_str()) {
        summary.action(format!("LaunchAgent 已是最新: {}", plist_path.display()));
    } else {
        summary.action(format!("写入 LaunchAgent: {}", plist_path.display()));
        if !dry_run {
            sys.write_file(&plist_path, &plist, 0o644)?;
        }
    }
    let manual_bootstrap = bootstrap_command_hint(&plist_path, sys);
    if dry_run {
        summary.action(format!("将执行: {manual_bootstrap}"));
    } else {
        activate_launch_agent(LAUNCH_AGENT_LABEL, &plist_path, sys, summary);
    }

    ensure_abw_installed(home, sys, dry_run, summary)?;
    install_skill_report(loaded, sys, dry_run, summary);
    summary.warn("如需 `abw --remote` 连接本机 Chrome，请先在 Chrome 打开 chrome://inspect/#remote-debugging 并开启「Allow remote debugging」");
    Ok(())
}

fn init_sink(
    loaded: &LoadedConfig,
    role: Role,
    sys: &dyn System,
    dry_run: bool,
    agentcookie_path: Option<&Path>,
    home: &Path,
    summary: &mut InitSummary,
) -> Result<()> {
    if role == Role::Sink {
        let sink_yaml_path = home.join(".config/agentcookie/sink.yaml");
        let existing = sys.read_to_string(&sink_yaml_path)?;
        let (content, changed) =
            templates::merge_sink_yaml(existing.as_deref(), &loaded.config.relay.target);
        if changed {
            if let Some(old) = &existing {
                let backup = backup_path(&sink_yaml_path, unix_now());
                summary.action(format!("备份已有 sink.yaml → {}", backup.display()));
                if !dry_run {
                    sys.write_file(&backup, old, 0o600)?;
                }
            }
            summary.action(format!(
                "写入 sink.yaml（live_cdp.enabled=false, skip_chrome_sqlite=true）: {}",
                sink_yaml_path.display()
            ));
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
    }

    let abx_exe = sys.current_exe()?;
    let units = templates::systemd_units(
        if role == Role::Sink { agentcookie_path } else { None },
        &abx_exe,
        &loaded.config.relay.listen,
        &loaded.config.relay.target,
        &templates::default_path_env(home),
    );
    let units_dir = home.join(".config/systemd/user");
    let mut unit_names: Vec<&str> = Vec::new();
    for unit in &units {
        unit_names.push(unit.name);
        let path = units_dir.join(unit.name);
        if sys.read_to_string(&path)?.as_deref() == Some(unit.content.as_str()) {
            summary.action(format!("systemd 单元已是最新: {}", path.display()));
            continue;
        }
        summary.action(format!("写入 systemd 单元: {}", path.display()));
        if !dry_run {
            sys.write_file(&path, &unit.content, 0o644)?;
        }
    }
    install_abw_and_skill(loaded, home, sys, dry_run, summary)?;
    let manual = format!(
        "systemctl --user daemon-reload && systemctl --user enable --now {}",
        unit_names.join(" ")
    );
    if dry_run {
        summary.action("将执行: systemctl --user daemon-reload");
        for name in &unit_names {
            summary.action(format!("将执行: systemctl --user enable --now {name}"));
        }
        return Ok(());
    }
    activate_systemd_units(&unit_names, sys, &manual, summary);
    summary.warn("systemd user 单元里的 PATH 为通用默认值；如 agent-browser / node 安装在其他目录，请编辑单元中的 Environment=PATH=...");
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
    match skill::install(loaded, &opts, None, sys) {
        Ok(out) => {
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
    for name in [UNIT_AGENTCOOKIE_SINK, UNIT_ABX_RELAY, UNIT_ABX_WATCH, UNIT_ABX_HUB, UNIT_ABX_NODE]
    {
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
            let failure =
                bootstrap_failure || (program == "systemctl" && self.fail_systemctl.get());
            let stderr = if bootstrap_failure {
                "Bootstrap failed: 5: Input/output error".to_string()
            } else if failure {
                "Failed to connect to bus".to_string()
            } else {
                String::new()
            };
            Ok(CommandOutput {
                code: Some(if bootstrap_failure { 5 } else { i32::from(failure) }),
                success: !failure,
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

    #[test]
    fn role_parse_and_detect() {
        assert_eq!(Role::parse("source").unwrap(), Role::Source);
        assert_eq!(Role::parse("sink-only").unwrap(), Role::SinkOnly);
        assert!(Role::parse("bogus").is_err());
        assert_eq!(Role::detect(true), Role::Source);
        assert_eq!(Role::detect(false), Role::Sink);
    }

    #[test]
    fn init_sink_writes_config_yaml_units_and_enables_systemd() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        let summary =
            run_init_with(&loaded, &InitOptions::default(), &sys, &NoopDownloader, &|_| None)
                .unwrap();
        assert_eq!(summary.role, "sink");
        // 默认配置
        let config_text = sys.get(&loaded.paths.config_path).unwrap();
        assert!(config_text.contains(MANAGED_MARKER));
        assert!(Config::parse(&config_text).is_ok());
        // sink.yaml
        let sink_yaml = sys.get(&home.path().join(".config/agentcookie/sink.yaml")).unwrap();
        assert!(sink_yaml.contains("live_cdp:"));
        assert!(sink_yaml.contains("enabled: false"));
        assert!(sink_yaml.contains("skip_chrome_sqlite: true"));
        // blocklist.yaml（Linux sink 缺省 allowlist-empty，必须显式生成 blocklist 策略）
        let blocklist = sys.get(&home.path().join(".config/agentcookie/blocklist.yaml")).unwrap();
        assert!(blocklist.contains(MANAGED_MARKER));
        assert!(blocklist.contains("policy: blocklist"));
        // systemd 单元
        for unit in [UNIT_AGENTCOOKIE_SINK, UNIT_ABX_RELAY, UNIT_ABX_WATCH] {
            let text = sys.get(&home.path().join(".config/systemd/user").join(unit)).unwrap();
            assert!(text.contains(MANAGED_MARKER), "{unit}");
        }
        let sink_unit =
            sys.get(&home.path().join(".config/systemd/user").join(UNIT_AGENTCOOKIE_SINK)).unwrap();
        assert!(sink_unit.contains("agentcookie-v1.11.0") && sink_unit.contains(" sink"));
        let commands = sys.commands.borrow().clone();
        assert!(commands.iter().any(|c| c == "systemctl --user daemon-reload"));
        assert!(commands.iter().any(|c| c.contains("enable --now agentcookie-sink.service")));
        assert_eq!(commands.iter().filter(|c| c.contains("enable --now")).count(), 3);
        // 幂等：再次 init 不重复写 sink.yaml 备份、单元仍最新
        sys.commands.borrow_mut().clear();
        let second =
            run_init_with(&loaded, &InitOptions::default(), &sys, &NoopDownloader, &|_| None)
                .unwrap();
        assert!(second.actions.iter().any(|a| a.contains("sink.yaml 已包含所需配置")));
        assert!(second.actions.iter().any(|a| a.contains("systemd 单元已是最新")));
    }

    #[test]
    fn init_sink_only_skips_sink_yaml_and_agentcookie_unit() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        let opts = InitOptions { role: Some("sink-only".into()), ..InitOptions::default() };
        let summary = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert_eq!(summary.role, "sink-only");
        assert!(sys.get(&home.path().join(".config/agentcookie/sink.yaml")).is_none());
        assert!(
            sys.get(&home.path().join(".config/systemd/user").join(UNIT_AGENTCOOKIE_SINK))
                .is_none()
        );
        assert!(sys.get(&home.path().join(".config/systemd/user").join(UNIT_ABX_RELAY)).is_some());
        assert!(sys.get(&home.path().join(".config/systemd/user").join(UNIT_ABX_WATCH)).is_some());
    }

    #[test]
    fn init_dry_run_writes_and_runs_nothing() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        let opts = InitOptions { dry_run: true, ..InitOptions::default() };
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
        let sys = FakeSys::default();
        sys.fail_systemctl.set(true);
        seed_agentcookie(&loaded, &sys);
        let summary =
            run_init_with(&loaded, &InitOptions::default(), &sys, &NoopDownloader, &|_| None)
                .unwrap();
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
        let loaded = loaded_in(home.path());
        let sys = FakeSys::default();
        seed_agentcookie(&loaded, &sys);
        let sink_path = home.path().join(".config/agentcookie/sink.yaml");
        sys.seed(&sink_path, "shared_secret: \"secret\"\n");
        let _ = run_init_with(&loaded, &InitOptions::default(), &sys, &NoopDownloader, &|_| None)
            .unwrap();
        let merged = sys.get(&sink_path).unwrap();
        assert!(merged.contains("shared_secret: \"secret\""));
        assert!(merged.contains("skip_chrome_sqlite: true"));
        assert!(merged.contains("live_cdp:"));
        let backups: Vec<String> = sys.list_dir(&home.path().join(".config/agentcookie")).unwrap();
        assert!(backups.iter().any(|n| n.starts_with("sink.yaml.bak.")), "{backups:?}");
    }

    #[test]
    fn init_source_on_macos_generates_yaml_plist_skill_and_abw() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        sys.seed(Path::new("/fake/bin/abw"), "binary");
        let opts = InitOptions {
            role: Some("source".into()),
            dry_run: false,
            sink_url: Some("http://10.37.52.33:9999".into()),
            ..InitOptions::default()
        };
        let summary = run_init_with(&loaded, &opts, &sys, &NoopDownloader, &|_| None).unwrap();
        assert_eq!(summary.role, "source");
        let source_yaml = sys.get(&home.path().join(".config/agentcookie/source.yaml")).unwrap();
        assert!(source_yaml.contains("url: \"http://10.37.52.33:9999\""));
        assert!(source_yaml.contains("db_path:"));
        let plist_path = home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_FILE);
        let plist = sys.get(&plist_path).unwrap();
        assert!(plist.contains("<string>--skip-local-storage</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(plist.contains("<key>SuccessfulExit</key>"));
        assert!(plist.contains("<integer>10</integer>"));
        assert!(plist.contains("agentcookie-source.log"));
        assert!(plist.contains("agentcookie-v1.11.0"));
        // launchctl bootstrap
        let commands = sys.commands.borrow().clone();
        assert!(
            commands.iter().any(|c| c.starts_with("launchctl bootstrap gui/501 ")),
            "{commands:?}"
        );
        // abw 安装
        assert!(sys.exists(&home.path().join(".local/bin/abw")));
        // skill 安装
        let skill_path = home.path().join(".agents/skills/agent-browser/SKILL.md");
        let skill_text = sys.get(&skill_path).unwrap();
        assert!(skill_text.contains("## abx 扩展"));
        assert!(skill_text.contains("Bash(abw:*)"));
        // 提醒 Chrome 远程调试
        assert!(summary.warnings.iter().any(|w| w.contains("chrome://inspect/#remote-debugging")));
    }

    #[test]
    fn init_source_retries_launchctl_bootstrap_after_bootout_race() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        sys.launchctl_bootstrap_failures.set(1);
        seed_agentcookie(&loaded, &sys);
        let summary =
            run_init_with(&loaded, &InitOptions::default(), &sys, &NoopDownloader, &|_| None)
                .unwrap();
        let commands = sys.commands.borrow().clone();
        let bootstraps =
            commands.iter().filter(|c| c.starts_with("launchctl bootstrap gui/501 ")).count();
        assert_eq!(bootstraps, 2, "{commands:?}");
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
    fn init_source_without_sink_url_skips_source_yaml_with_warning() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        let summary =
            run_init_with(&loaded, &InitOptions::default(), &sys, &NoopDownloader, &|_| None)
                .unwrap();
        assert_eq!(summary.role, "source");
        assert!(sys.get(&home.path().join(".config/agentcookie/source.yaml")).is_none());
        assert!(summary.warnings.iter().any(|w| w.contains("--sink-url")));
        // 未找到同目录 abw 时给出警告而不是失败
        assert!(summary.warnings.iter().any(|w| w.contains("abw")));
        // plist 仍然写入
        assert!(
            sys.get(&home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_FILE)).is_some()
        );
    }

    #[test]
    fn uninstall_removes_managed_files_and_restores_skill_backup() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys);
        // 预置旧官方 skill 备份（init 会安装托管 skill，uninstall 应恢复备份）
        let skill_path = home.path().join(".agents/skills/agent-browser/SKILL.md");
        sys.seed(&skill_path.with_file_name("SKILL.md.bak.1"), "OLD OFFICIAL SKILL");
        // 预置用户自有配置（无标记）
        let user_cfg = home.path().join(".config/agentcookie/custom.yaml");
        sys.seed(&user_cfg, "mine: true\n");
        let _ = run_init_with(&loaded, &InitOptions::default(), &sys, &NoopDownloader, &|_| None)
            .unwrap();
        sys.commands.borrow_mut().clear();

        let summary = run_uninstall(&loaded, false, &sys).unwrap();
        assert_eq!(summary.role, "uninstall");
        assert!(
            sys.get(&home.path().join(".config/systemd/user").join(UNIT_AGENTCOOKIE_SINK))
                .is_none()
        );
        assert!(sys.get(&home.path().join(".config/systemd/user").join(UNIT_ABX_RELAY)).is_none());
        assert!(sys.get(&home.path().join(".config/systemd/user").join(UNIT_ABX_WATCH)).is_none());
        assert!(sys.get(&loaded.paths.config_path).is_none());
        assert!(sys.get(&home.path().join(".config/agentcookie/sink.yaml")).is_none());
        // skill 恢复为旧内容
        assert_eq!(sys.get(&skill_path).as_deref(), Some("OLD OFFICIAL SKILL"));
        // 用户自有配置保留
        assert!(sys.exists(&user_cfg));
        // 数据目录保留
        assert!(sys.exists(&agentcookie::managed_binary_path(&loaded.paths)));
        let commands = sys.commands.borrow().clone();
        assert!(commands.iter().any(|c| c.starts_with("systemctl --user disable --now")));
        // dry-run 不改文件
        let sys2 = FakeSys { uid: Some(501), ..FakeSys::default() };
        seed_agentcookie(&loaded, &sys2);
        let _ = run_init_with(&loaded, &InitOptions::default(), &sys2, &NoopDownloader, &|_| None)
            .unwrap();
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
    fn init_node_role_writes_config_unit_and_skips_agentcookie() {
        let home = tempfile::TempDir::new().unwrap();
        let loaded = LoadedConfig {
            config: Config::default(),
            paths: Paths::resolve(home.path(), |_| None),
            rules: DomainRules::default(),
            max_cookies: 3000,
        };
        let sys = FakeSys { is_macos: false, uid: Some(501), ..FakeSys::default() };
        let opts = InitOptions {
            role: Some("node".into()),
            node_id: Some("mac-1".into()),
            listen: Some("0.0.0.0:7940".into()),
            hub: Some("10.66.0.5:7940".into()),
            token: Some("secret".into()),
            ..InitOptions::default()
        };
        let summary = run_init_with(&loaded, &opts, &sys, &CurlDownloader, &|_| None).unwrap();
        assert_eq!(summary.role, "node");
        let config_text = sys.get(&loaded.paths.config_path).unwrap();
        let config = Config::parse(&config_text).unwrap();
        assert_eq!(config.node.id.as_deref(), Some("mac-1"));
        assert_eq!(config.node.hub.as_deref(), Some("10.66.0.5:7940"));
        assert_eq!(config.node.token, "secret");
        assert_eq!(config.node.node_key.as_deref().map(str::len), Some(64));
        let unit = sys.get(&home.path().join(".config/systemd/user/abx-node.service")).unwrap();
        assert!(unit.contains("ExecStart="), "{unit}");
        assert!(unit.contains(" node\n"), "{unit}");
        // node 角色不下载 agentcookie
        assert!(sys.commands.borrow().iter().all(|c| !c.contains("agentcookie")));
    }

    #[test]
    fn init_node_macos_creates_log_dir_and_clears_stale_hub_on_hub_role() {
        let home = tempfile::TempDir::new().unwrap();
        let loaded = LoadedConfig {
            config: Config::default(),
            paths: Paths::resolve(home.path(), |_| None),
            rules: DomainRules::default(),
            max_cookies: 3000,
        };
        // 旧配置：无管理标记，且已有上游 hub。
        let old_cfg =
            "[watch]\ninterval_ms = 4000\n\n[node]\nhub = \"10.0.0.1:7940\"\ntoken = \"old\"\n";
        let sys = FakeSys { is_macos: true, uid: Some(501), ..FakeSys::default() };
        sys.seed(&loaded.paths.config_path, old_cfg);
        let opts = InitOptions {
            role: Some("node".into()),
            node_id: Some("mac-1".into()),
            hub: Some("10.66.0.5:7940".into()),
            token: Some("secret".into()),
            ..InitOptions::default()
        };
        run_init_with(&loaded, &opts, &sys, &CurlDownloader, &|_| None).unwrap();
        let config_text = sys.get(&loaded.paths.config_path).unwrap();
        assert!(config_text.starts_with(MANAGED_MARKER), "{config_text}");
        let config = Config::parse(&config_text).unwrap();
        assert_eq!(config.watch.interval_ms, 4000);
        assert_eq!(config.node.hub.as_deref(), Some("10.66.0.5:7940"));
        // macOS 安装 node LaunchAgent 前应创建 ~/.abx 日志目录。
        assert!(
            sys.created_dirs.borrow().iter().any(|dir| dir == &home.path().join(".abx")),
            "应创建 ~/.abx: {:?}",
            sys.created_dirs.borrow()
        );

        // 切换为 hub 角色：清空旧的上游 hub。
        let sys2 = FakeSys { is_macos: false, uid: Some(501), ..FakeSys::default() };
        sys2.seed(&loaded.paths.config_path, &config_text);
        let hub_opts = InitOptions {
            role: Some("hub".into()),
            node_id: Some("hub-1".into()),
            token: Some("secret".into()),
            ..InitOptions::default()
        };
        run_init_with(&loaded, &hub_opts, &sys2, &CurlDownloader, &|_| None).unwrap();
        let hub_cfg = Config::parse(&sys2.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(hub_cfg.node.id.as_deref(), Some("hub-1"));
        assert!(hub_cfg.node.hub.is_none(), "hub 角色不应保留上游 hub");
    }

    #[test]
    fn init_hub_defaults_to_hostname_random_token_and_all_interfaces() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys {
            is_macos: true,
            uid: Some(501),
            hostname: Some("Yinhf's MacBook-Pro.local".into()),
            ..FakeSys::default()
        };
        let opts = InitOptions { role: Some("hub".into()), ..InitOptions::default() };
        let summary = run_init_with(&loaded, &opts, &sys, &CurlDownloader, &|_| None).unwrap();
        let config = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(config.node.id.as_deref(), Some("Yinhf-s-MacBook-Pro.local"));
        assert_eq!(config.node.listen, "0.0.0.0:7940");
        assert_eq!(config.node.token.len(), 64);
        assert!(config.node.token.bytes().all(|b| b.is_ascii_hexdigit()), "{}", config.node.token);
        assert!(
            summary
                .actions
                .iter()
                .any(|a| a.contains(&format!("已自动生成共享 token: {}", config.node.token))),
            "{:?}",
            summary.actions
        );
        assert!(
            summary.actions.iter().any(|a| a.contains("abx init --as node --hub <本机IP>:7940")),
            "{:?}",
            summary.actions
        );
    }

    #[test]
    fn init_hub_dry_run_plans_defaults_without_writing_or_generating_token() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { hostname: Some("hub-host".into()), ..FakeSys::default() };
        let opts =
            InitOptions { role: Some("hub".into()), dry_run: true, ..InitOptions::default() };
        let summary = run_init_with(&loaded, &opts, &sys, &CurlDownloader, &|_| None).unwrap();
        assert!(summary.dry_run);
        assert!(sys.get(&loaded.paths.config_path).is_none());
        assert!(
            summary.actions.iter().any(|a| a.contains("将自动生成 32 字节随机共享 token")),
            "{:?}",
            summary.actions
        );
        assert!(
            !summary.actions.iter().any(|a| a.contains("已自动生成共享 token")),
            "{:?}",
            summary.actions
        );
    }

    #[test]
    fn init_node_uses_hostname_id_and_generates_node_key_without_token() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys { hostname: Some("my-mac".into()), ..FakeSys::default() };
        let opts = InitOptions {
            role: Some("node".into()),
            hub: Some("10.66.0.5:7940".into()),
            ..InitOptions::default()
        };
        run_init_with(&loaded, &opts, &sys, &CurlDownloader, &|_| None).unwrap();
        let config = Config::parse(&sys.get(&loaded.paths.config_path).unwrap()).unwrap();
        assert_eq!(config.node.id.as_deref(), Some("my-mac"));
        assert_eq!(config.node.listen, "127.0.0.1:7940");
        assert!(config.node.token.is_empty(), "新节点不应要求手工 token");
        let key = config.node.node_key.as_deref().unwrap_or_default();
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}
