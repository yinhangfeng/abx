//! `abx init` / `abx uninstall` 用到的纯字符串模板：默认配置、sink/source YAML、
//! `systemd` user 单元与 macOS `LaunchAgent` plist。这里只做字符串生成，不触碰文件系统。

use std::fmt::Write as _;
use std::path::Path;

use abx_core::config::NodeConfig;

/// 配置文件 / YAML / systemd 单元中的托管标记（行注释）。
pub const MANAGED_MARKER: &str = "# managed by abx";
/// plist 中的托管标记（XML 注释）。
pub const PLIST_MARKER: &str = "<!-- managed by abx -->";
/// `LaunchAgent` 的 label。
pub const LAUNCH_AGENT_LABEL: &str = "com.yinhangfeng.agentcookie-source";
/// `LaunchAgent` 文件名。
pub const LAUNCH_AGENT_FILE: &str = "com.yinhangfeng.agentcookie-source.plist";
/// node 网络 hub 角色的 `LaunchAgent` label。
pub const LAUNCH_AGENT_HUB_LABEL: &str = "com.yinhangfeng.abx-hub";
/// node 网络 hub 角色的 `LaunchAgent` 文件名。
pub const LAUNCH_AGENT_HUB_FILE: &str = "com.yinhangfeng.abx-hub.plist";
/// node 网络 node 角色的 `LaunchAgent` label。
pub const LAUNCH_AGENT_NODE_LABEL: &str = "com.yinhangfeng.abx-node";
/// node 网络 node 角色的 `LaunchAgent` 文件名。
pub const LAUNCH_AGENT_NODE_FILE: &str = "com.yinhangfeng.abx-node.plist";
/// cookie sink 的 `LaunchAgent` label。
pub const LAUNCH_AGENT_SINK_LABEL: &str = "com.yinhangfeng.abx-sink";
/// cookie sink 的 `LaunchAgent` 文件名。
pub const LAUNCH_AGENT_SINK_FILE: &str = "com.yinhangfeng.abx-sink.plist";
/// watch 的 `LaunchAgent` label。
pub const LAUNCH_AGENT_WATCH_LABEL: &str = "com.yinhangfeng.abx-watch";
/// watch 的 `LaunchAgent` 文件名。
pub const LAUNCH_AGENT_WATCH_FILE: &str = "com.yinhangfeng.abx-watch.plist";
/// systemd 单元名：agentcookie sink。
pub const UNIT_AGENTCOOKIE_SINK: &str = "agentcookie-sink.service";
/// systemd 单元名：abx watch。
pub const UNIT_ABX_WATCH: &str = "abx-watch.service";
/// systemd 单元名：abx hub。
pub const UNIT_ABX_HUB: &str = "abx-hub.service";
/// systemd 单元名：abx node。
pub const UNIT_ABX_NODE: &str = "abx-node.service";
/// macOS Chrome 默认 Cookies 数据库路径（相对用户主目录）。
pub const DEFAULT_CHROME_DB_REL: &str = "Library/Application Support/Google/Chrome/Default/Cookies";

/// 首次 `abx init` 生成的带注释默认配置（必须能被 `Config::parse` 正常解析）。
#[must_use]
pub fn default_config_toml() -> String {
    format!(
        "{MANAGED_MARKER}\n\
# abx 配置文件（首次 `abx init` 生成；可按需修改，重启相关服务后生效）\n\
\n\
# agent-browser 可执行文件路径（留空则从 PATH 查找；也可用 ABX_AGENT_BROWSER 覆盖）\n\
# agent_browser_path = \"/usr/local/bin/agent-browser\"\n\
\n\
# storageState 与 agentcookie sidecar 路径（默认值如下，可用环境变量覆盖）\n\
# state_path = \"~/.cache/abx/state.json\"\n\
# sidecar_db = \"~/.agentcookie/cookies-plain.db\"\n\
\n\
[watch]\n\
interval_ms = 5000\n\
\n\
[remote]\n\
# 远程 Chrome 调试默认端口（abx connect --remote / 节点 chrome_port 未指定端口时使用）\n\
port = 9222\n\
\n\
[cookie]\n\
max = 3000\n\
\n\
[node]\n\
# 本机角色：hub（同时是完整节点，可访问其他节点）或 node；旧配置缺省时按形态自动迁移\n\
# role = \"node\"\n\
# 节点显示名（可改名且网络内唯一；物理身份由 node_key 派生的不可变 uid 决定）\n\
# id = \"mac-1\"\n\
# 节点说明（展示给 agent / hub 管理员，帮助选择 cookie source；不要写敏感信息）\n\
# description = \"Mac 工作机：Figma / Slack\"\n\
# uid 由 node_key 自动派生（可省略，加载/迁移时补齐）；改名不影响 uid/密钥/审批\n\
# uid = \"u...\"\n\
listen = \"{listen}\"\n\
# 注册给 hub 的直连地址（留空则由 hub 使用来源 IP + listen 端口）\n\
# advertise = \"192.168.1.10:7940\"\n\
# 节点身份根密钥（hub/node 都由 abx init 自动生成；每个上游或自身身份独立派生密钥）\n\
# node_key = \"自动生成\"\n\
# hub 角色的网络共享 token（node 角色使用各 [[node.hubs]] 条目自己的 token）\n\
network_token = \"\"\n\
# cookie 同步角色：source / sink / off（abx init 按平台自动配置）\n\
# cookie_sync = \"source\"\n\
# 本机 Chrome / 远程端口的入站访问策略：all（所有已批准节点）或 allowlist（仅 [[node.peers]] 中 allow_chrome = true）\n\
chrome_access = \"all\"\n\
# 除 remote.port 与 cookie sink 端口外额外允许转发的本地目标端口\n\
# allowed_ports = [9223]\n\
\n\
# 通过 `abx node hub add <host[:port]>` 添加 hub（端口缺省 7940，自动发现名称/uid）；可配置多个：\n\
# [[node.hubs]]\n\
# uid = \"u...\"          # hub 稳定 uid（路由/密钥绑定）\n\
# name = \"win11\"        # hub 当前显示名快照\n\
# key_salt = \"\"         # 旧配置迁移沿用旧盐，保证已批准密钥不变\n\
# address = \"10.66.0.5:7940\"\n\
# network_token = \"\"\n\
\n\
# 统一的对端配置：send_cookie 控制本机是否向对端推送 cookie（出站），\n\
# allow_chrome 控制是否允许对端连接本机 Chrome（入站，需 chrome_access = \"allowlist\"）。\n\
# 新增 hub 默认不推送 cookie；如需同步，在 source 上执行 `abx node peer set <peer> --send-cookie on`。\n\
# [[node.peers]]\n\
# name = \"win11\"\n\
# hub = \"u...\"           # 经由哪个已配置 hub（hub uid）\n\
# node_id = \"hub\"        # 目标当前显示名；\"hub\" 表示 hub 自身\n\
# node_uid = \"u...\"     # 目标稳定 uid（经 hub Lookup 绑定）\n\
# enabled = true\n\
# send_cookie = false\n\
# allow_chrome = false\n",
        listen = abx_core::config::DEFAULT_NODE_LISTEN,
    )
}

/// 生成或替换 `[node]` 配置节，保留文件中其他内容与注释。
#[must_use]
pub fn merge_node_config(existing: &str, node: &NodeConfig) -> String {
    let mut section = String::from("[node]\n");
    if let Some(role) = node.role {
        let _ = writeln!(section, "role = {}", toml_string(role.as_str()));
    }
    if let Some(id) = node.id.as_deref().filter(|v| !v.trim().is_empty()) {
        let _ = writeln!(section, "id = {}", toml_string(id));
    }
    if !node.description.trim().is_empty() {
        let _ = writeln!(section, "description = {}", toml_string(node.description.trim()));
    }
    if let Some(uid) = node.uid.as_deref().filter(|v| !v.trim().is_empty()) {
        let _ = writeln!(section, "uid = {}", toml_string(uid));
    }
    let _ = writeln!(section, "listen = {}", toml_string(&node.listen));
    if let Some(advertise) = node.advertise.as_deref().filter(|v| !v.trim().is_empty()) {
        let _ = writeln!(section, "advertise = {}", toml_string(advertise));
    }
    if !node.allowed_ports.is_empty() {
        let ports: Vec<String> = node.allowed_ports.iter().map(ToString::to_string).collect();
        let _ = writeln!(section, "allowed_ports = [{}]", ports.join(", "));
    }
    if let Some(key) = node.node_key.as_deref().filter(|v| !v.trim().is_empty()) {
        let _ = writeln!(section, "node_key = {}", toml_string(key));
    }
    let _ = writeln!(section, "network_token = {}", toml_string(&node.network_token));
    let _ = writeln!(section, "cookie_sync = {}", toml_string(node.cookie_sync.as_str()));
    let _ = writeln!(section, "chrome_access = {}", toml_string(node.chrome_access.as_str()));
    for hub in &node.hubs {
        let _ = writeln!(section, "\n[[node.hubs]]");
        if !hub.uid.trim().is_empty() {
            let _ = writeln!(section, "uid = {}", toml_string(&hub.uid));
        }
        let _ = writeln!(section, "name = {}", toml_string(&hub.name));
        if !hub.key_salt.trim().is_empty() {
            let _ = writeln!(section, "key_salt = {}", toml_string(&hub.key_salt));
        }
        let _ = writeln!(section, "address = {}", toml_string(&hub.address));
        let _ = writeln!(section, "network_token = {}", toml_string(&hub.network_token));
    }
    for peer in &node.peers {
        let _ = writeln!(section, "\n[[node.peers]]");
        let _ = writeln!(section, "name = {}", toml_string(&peer.name));
        let _ = writeln!(section, "hub = {}", toml_string(&peer.hub));
        let _ = writeln!(section, "node_id = {}", toml_string(&peer.node_id));
        if !peer.node_uid.trim().is_empty() {
            let _ = writeln!(section, "node_uid = {}", toml_string(&peer.node_uid));
        }
        let _ = writeln!(section, "enabled = {}", peer.enabled);
        let _ = writeln!(section, "send_cookie = {}", peer.send_cookie);
        let _ = writeln!(section, "allow_chrome = {}", peer.allow_chrome);
    }

    let lines: Vec<&str> = existing.split_inclusive('\n').collect();
    let start = lines.iter().position(|line| is_table_header(line, "node"));
    let mut output = String::new();
    if let Some(start) = start {
        let end = lines
            .iter()
            .enumerate()
            .skip(start + 1)
            .find(|(_, line)| {
                let trimmed = line.trim_start();
                trimmed.starts_with('[')
                    && !trimmed.starts_with("[node.")
                    && !trimmed.starts_with("[[node.")
            })
            .map_or(lines.len(), |(idx, _)| idx);
        for line in &lines[..start] {
            output.push_str(line);
        }
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&section);
        for line in &lines[end..] {
            output.push_str(line);
        }
    } else {
        output.push_str(existing);
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        if !output.is_empty() && !output.ends_with("\n\n") {
            output.push('\n');
        }
        output.push_str(&section);
    }
    // 旧配置若没有管理标记，init 修改后补上标记，确保 uninstall 能清理其中的 [node] 字段。
    if !existing.trim().is_empty() && !output.contains(MANAGED_MARKER) {
        output = format!("{MANAGED_MARKER}\n{output}");
    }
    output
}

fn is_table_header(line: &str, name: &str) -> bool {
    let before_comment = line.split('#').next().unwrap_or("").trim();
    before_comment == format!("[{name}]")
}

fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

/// `abx init` 生成默认 agentcookie blocklist.yaml（仅用于本机 `agentcookie export` 过滤）。
#[must_use]
pub fn blocklist_yaml_template() -> String {
    format!("{MANAGED_MARKER}\nversion: 1\npolicy: blocklist\ndomains: []\n")
}

/// 校验 hub 名称（用于 CLI 名称、服务 label 与配置目录，避免路径/XML 注入）。
///
/// # Errors
///
/// 名称为空、过长或包含 `[A-Za-z0-9_-]` 之外字符时返回错误。
pub fn validate_hub_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || name.len() > 64 {
        return Err("hub 名称不能为空且不超过 64 个字符".to_string());
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        return Err("hub 名称仅允许字母、数字、`-` 与 `_`".to_string());
    }
    Ok(())
}

/// 校验对端（`[[node.peers]]`）在本机的别名（与 hub 名称使用相同的安全字符集）。
///
/// # Errors
///
/// 为空、超长或包含不安全字符时返回错误文本。
pub fn validate_peer_name(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err("对端名称不能为空且不超过 64 个字符".to_string());
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        return Err("对端名称仅允许字母、数字、`-` 与 `_`".to_string());
    }
    Ok(())
}

/// `abx watch` 的 `LaunchAgent` plist。
#[must_use]
pub fn watch_launch_agent_plist(abx_path: &Path, log_path: &Path, path_env: &str) -> String {
    let args = vec![abx_path.to_string_lossy().into_owned(), "watch".to_string()];
    launch_agent_with_args(LAUNCH_AGENT_WATCH_LABEL, &args, log_path, path_env)
}

/// 生成 `abx hub` / `abx node` 常驻服务的 macOS `LaunchAgent` plist。
#[must_use]
pub fn node_launch_agent_plist(
    is_hub: bool,
    abx_path: &Path,
    log_path: &Path,
    path_env: &str,
) -> String {
    let (label, subcommand) =
        if is_hub { (LAUNCH_AGENT_HUB_LABEL, "hub") } else { (LAUNCH_AGENT_NODE_LABEL, "node") };
    let args = vec![abx_path.to_string_lossy().into_owned(), subcommand.to_string()];
    launch_agent_with_args(label, &args, log_path, path_env)
}

fn launch_agent_with_args(
    label: &str,
    program_args: &[String],
    log_path: &Path,
    path_env: &str,
) -> String {
    let log = xml_escape(&log_path.to_string_lossy());
    let env_path = xml_escape(path_env);
    let mut args_xml = String::new();
    for arg in program_args {
        let _ = writeln!(args_xml, "    <string>{}</string>", xml_escape(arg));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
{PLIST_MARKER}\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>Label</key>\n\
  <string>{label}</string>\n\
  <key>ProgramArguments</key>\n\
  <array>\n\
{args_xml}\
  </array>\n\
  <key>RunAtLoad</key>\n\
  <true/>\n\
  <key>KeepAlive</key>\n\
  <dict>\n\
    <key>SuccessfulExit</key>\n\
    <false/>\n\
  </dict>\n\
  <key>ThrottleInterval</key>\n\
  <integer>10</integer>\n\
  <key>StandardOutPath</key>\n\
  <string>{log}</string>\n\
  <key>StandardErrorPath</key>\n\
  <string>{log}</string>\n\
  <key>EnvironmentVariables</key>\n\
  <dict>\n\
    <key>PATH</key>\n\
    <string>{env_path}</string>\n\
  </dict>\n\
</dict>\n\
</plist>\n"
    )
}

/// 一个 systemd user 单元（文件名 + 内容）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemdUnit {
    /// 单元文件名（如 `abx-watch.service`）。
    pub name: &'static str,
    /// 文件内容。
    pub content: String,
}

/// 生成 Linux 侧 `abx watch` 的 `systemd` user 单元。
///
/// 参数保留为兼容旧调用；原生 cookie 同步不再安装 `agentcookie-sink` 单元。
#[must_use]
pub fn systemd_units(
    _agentcookie_path: Option<&Path>,
    abx_path: &Path,
    path_env: &str,
) -> Vec<SystemdUnit> {
    let abx = systemd_quote(&abx_path.to_string_lossy());
    let mut units = Vec::new();
    units.push(SystemdUnit {
        name: UNIT_ABX_WATCH,
        content: format!(
            "{MANAGED_MARKER}\n\
[Unit]\n\
Description=abx watch（由 abx 管理）\n\
After=network.target\n\
\n\
[Service]\n\
Type=simple\n\
WorkingDirectory=%h\n\
Environment=\"PATH={path_env}\"\n\
ExecStart={abx} watch\n\
Restart=on-failure\n\
RestartSec=3\n\
\n\
[Install]\n\
WantedBy=default.target\n"
        ),
    });
    units
}

/// 生成 `abx hub` / `abx node` 常驻服务的 Linux `systemd` user 单元。
#[must_use]
pub fn node_systemd_unit(is_hub: bool, abx_path: &Path, path_env: &str) -> SystemdUnit {
    let (name, subcommand, desc) = if is_hub {
        (UNIT_ABX_HUB, "hub", "abx hub 节点网络（由 abx 管理）")
    } else {
        (UNIT_ABX_NODE, "node", "abx node 节点网络（由 abx 管理）")
    };
    let abx = systemd_quote(&abx_path.to_string_lossy());
    SystemdUnit {
        name,
        content: format!(
            "{MANAGED_MARKER}\n\
[Unit]\n\
Description={desc}\n\
After=network-online.target\n\
Wants=network-online.target\n\
\n\
[Service]\n\
Type=simple\n\
WorkingDirectory=%h\n\
Environment=\"PATH={path_env}\"\n\
ExecStart={abx} {subcommand}\n\
Restart=on-failure\n\
RestartSec=3\n\
\n\
[Install]\n\
WantedBy=default.target\n"
        ),
    }
}

/// 生成服务单元/LaunchAgent 使用的 `PATH`（使用真实家目录，避免 systemd/launchd 不展开 `$HOME`）。
#[must_use]
pub fn default_path_env(home: &Path) -> String {
    format!(
        "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:{}:{}",
        home.join(".local/bin").display(),
        home.join(".cargo/bin").display()
    )
}

fn systemd_quote(value: &str) -> String {
    if value.contains(char::is_whitespace) || value.contains('"') {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

fn xml_escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_parseable_and_matches_defaults() {
        let text = default_config_toml();
        let cfg = abx_core::config::Config::parse(&text).expect("default config parse");
        assert_eq!(cfg, abx_core::config::Config::default());
    }

    #[test]
    fn blocklist_template_is_valid_yaml_shape() {
        let text = blocklist_yaml_template();
        assert!(text.contains("policy: blocklist"));
        assert!(text.contains("domains: []"));
        assert!(text.contains(MANAGED_MARKER));
    }

    #[test]
    fn plist_and_systemd_watch_only_have_required_keys() {
        let plist = watch_launch_agent_plist(
            Path::new("/usr/local/bin/abx"),
            Path::new("/Users/test/.abx/abx-watch.log"),
            "PATH=/usr/bin:/bin",
        );
        assert!(plist.contains(LAUNCH_AGENT_WATCH_LABEL));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(plist.contains("abx"));
        assert!(plist.contains("watch"));

        let units = systemd_units(None, Path::new("/usr/local/bin/abx"), "PATH=/usr/bin:/bin");
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].name, UNIT_ABX_WATCH);
        assert!(units[0].content.contains("abx"));
        assert!(units[0].content.contains("watch"));
    }

    #[test]
    fn paths_with_spaces_are_quoted_in_systemd() {
        let units = systemd_units(
            None,
            Path::new("/Users/me/My Apps/abx"),
            "PATH=/usr/local/bin:/usr/bin:/bin",
        );
        assert!(units[0].content.contains("\"/Users/me/My Apps/abx\""));
    }

    #[test]
    fn merge_node_config_inserts_and_replaces_preserving_other_sections() {
        let node = NodeConfig {
            id: Some("mac-1".into()),
            hubs: vec![abx_core::config::NodeHub {
                uid: "u-home".into(),
                name: "home".into(),
                key_salt: String::new(),
                address: "10.0.0.2:7940".into(),
                network_token: "tok".into(),
            }],
            ..NodeConfig::default()
        };
        let merged = merge_node_config("# custom comment\n[remote]\nport = 9333\n", &node);
        assert!(merged.contains("# custom comment"));
        assert!(merged.contains("port = 9333"));
        let cfg = abx_core::config::Config::parse(&merged).unwrap();
        assert_eq!(cfg.node.id.as_deref(), Some("mac-1"));
        assert_eq!(cfg.node.hubs[0].name, "home");
        assert_eq!(cfg.remote.port, 9333);
    }

    #[test]
    fn node_service_templates_use_hub_and_node_subcommands() {
        let hub = node_systemd_unit(true, Path::new("/usr/local/bin/abx"), "PATH=/usr/bin:/bin");
        assert_eq!(hub.name, UNIT_ABX_HUB);
        assert!(hub.content.contains("hub"));
        let node = node_systemd_unit(false, Path::new("/usr/local/bin/abx"), "PATH=/usr/bin:/bin");
        assert_eq!(node.name, UNIT_ABX_NODE);
        assert!(node.content.contains("node"));
    }
}
