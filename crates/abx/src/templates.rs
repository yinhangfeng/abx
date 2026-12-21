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
/// systemd 单元名：agentcookie sink。
pub const UNIT_AGENTCOOKIE_SINK: &str = "agentcookie-sink.service";
/// systemd 单元名：abx relay。
pub const UNIT_ABX_RELAY: &str = "abx-relay.service";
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
[relay]\n\
listen = \"127.0.0.1:9999\"\n\
target = \"127.0.0.1:9998\"\n\
\n\
[remote]\n\
# host = \"n37\"\n\
port = 9222\n\
\n\
[cookie]\n\
max = 3000\n\
\n\
[node]\n\
# 节点 id（abx hub / abx node / abw --node 使用；可用 ABX_NODE_ID 覆盖）\n\
# id = \"mac-1\"\n\
listen = \"{listen}\"\n\
# 注册给 hub 的直连地址（留空则由 hub 使用来源 IP + listen 端口）\n\
# advertise = \"192.168.1.10:7940\"\n\
# 上游 hub 地址（abx node / abw --node / abx connect 使用）\n\
# hub = \"10.66.0.5:7940\"\n\
# 节点私钥（abx init --as node 自动生成，用于向 hub 申请加入；可用 ABX_NODE_KEY 覆盖）\n\
# node_key = \"自动生成\"\n\
# 共享 token（通过 hub 审批后自动下发写入，通常无需手工填写）\n\
# 除 remote.port 外额外允许经节点网络转发的本地目标端口（默认只允许 remote.port）\n\
# allowed_ports = [9223]\n\
token = \"\"\n",
        listen = abx_core::config::DEFAULT_NODE_LISTEN,
    )
}

/// 生成或替换 `[node]` 配置节，保留文件中其他内容与注释。
#[must_use]
pub fn merge_node_config(existing: &str, node: &NodeConfig) -> String {
    let mut section = String::from("[node]\n");
    if let Some(id) = node.id.as_deref().filter(|v| !v.trim().is_empty()) {
        let _ = writeln!(section, "id = {}", toml_string(id));
    }
    let _ = writeln!(section, "listen = {}", toml_string(&node.listen));
    if let Some(advertise) = node.advertise.as_deref().filter(|v| !v.trim().is_empty()) {
        let _ = writeln!(section, "advertise = {}", toml_string(advertise));
    }
    if let Some(hub) = node.hub.as_deref().filter(|v| !v.trim().is_empty()) {
        let _ = writeln!(section, "hub = {}", toml_string(hub));
    }
    if !node.allowed_ports.is_empty() {
        let ports: Vec<String> = node.allowed_ports.iter().map(ToString::to_string).collect();
        let _ = writeln!(section, "allowed_ports = [{}]", ports.join(", "));
    }
    if let Some(key) = node.node_key.as_deref().filter(|v| !v.trim().is_empty()) {
        let _ = writeln!(section, "node_key = {}", toml_string(key));
    }
    let _ = writeln!(section, "token = {}", toml_string(&node.token));

    let lines: Vec<&str> = existing.split_inclusive('\n').collect();
    let start = lines.iter().position(|line| is_table_header(line, "node"));
    let mut output = String::new();
    if let Some(start) = start {
        let end = lines
            .iter()
            .enumerate()
            .skip(start + 1)
            .find(|(_, line)| line.trim_start().starts_with('['))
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
    // 旧配置若没有管理标记，init 修改后补上标记，确保 uninstall 能清理其中的 [node].token。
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

/// 新建 sink.yaml 的模板（含 `live_cdp.enabled: false` 与 `skip_chrome_sqlite: true`）。
#[must_use]
pub fn sink_yaml_template(listen_addr: &str) -> String {
    format!(
        "{MANAGED_MARKER}\n\
# agentcookie sink 配置（由 abx 生成；shared_secret / 配对等请按 agentcookie 文档补充，abx 不覆盖已有字段）\n\
listen:\n  addr: \"{listen_addr}\"\n\
live_cdp:\n  enabled: false\n\
skip_chrome_sqlite: true\n"
    )
}

/// 合并已有 sink.yaml：缺失的关键项按行追加，已有内容与用户字段保留。
///
/// 返回 `(合并后内容, 是否有改动)`；`existing` 为 `None` 时直接生成模板。
#[must_use]
pub fn merge_sink_yaml(existing: Option<&str>, listen_addr: &str) -> (String, bool) {
    let Some(existing) = existing else {
        return (sink_yaml_template(listen_addr), true);
    };
    let lower = existing.to_ascii_lowercase();
    let mut merged = existing.to_string();
    if !merged.ends_with('\n') {
        merged.push('\n');
    }
    let mut changed = false;
    let mut appended = String::new();
    if !lower.contains("live_cdp") {
        appended.push_str("live_cdp:\n  enabled: false\n");
    }
    if !lower.contains("skip_chrome_sqlite") {
        appended.push_str("skip_chrome_sqlite: true\n");
    }
    if !lower.contains("listen") && !lower.contains("addr:") {
        let _ = write!(appended, "listen:\n  addr: \"{listen_addr}\"\n");
    }
    if !appended.is_empty() {
        if !merged.contains(MANAGED_MARKER) {
            let _ = writeln!(merged, "{MANAGED_MARKER} (merged)");
        }
        merged.push_str(&appended);
        changed = true;
    }
    (merged, changed)
}

/// 生成 source.yaml 模板（`sink.url` 必填；`shared_secret` 留待用户补充）。
#[must_use]
pub fn source_yaml(sink_url: &str, chrome_db_path: &str) -> String {
    format!(
        "{MANAGED_MARKER}\n\
# agentcookie source 配置（由 abx 生成；请按 agentcookie 文档填写 security.shared_secret 等配对字段）\n\
sink:\n  url: \"{}\"\n\
chrome:\n  db_path: \"{}\"\n\
security:\n  shared_secret: \"\"\n",
        yaml_escape(sink_url),
        yaml_escape(chrome_db_path)
    )
}

/// `source.yaml` 的写入决策。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceYamlDecision {
    /// 已有配置：原样保留，不写文件。
    KeepExisting,
    /// 缺少 `--sink-url` 且没有现有配置：跳过写入并提示。
    SkipMissingSinkUrl,
    /// 写入新内容（可能是全新文件，也可能是补全后的合并结果）。
    Write {
        /// 要写入的完整内容。
        content: String,
        /// 写入前是否需要备份旧文件。
        backup_existing: bool,
    },
}

/// 决定 `source.yaml` 如何处理：已有则保留（不覆盖关键字段）；缺失 `sink.url` 则跳过。
#[must_use]
pub fn decide_source_yaml(
    existing: Option<&str>,
    sink_url: Option<&str>,
    chrome_db_path: &str,
) -> SourceYamlDecision {
    match (existing, sink_url) {
        (Some(_), None) => SourceYamlDecision::KeepExisting,
        (None, None) => SourceYamlDecision::SkipMissingSinkUrl,
        (None, Some(url)) => SourceYamlDecision::Write {
            content: source_yaml(url, chrome_db_path),
            backup_existing: false,
        },
        (Some(existing), Some(url)) => {
            let lower = existing.to_ascii_lowercase();
            if lower.contains("sink:") && lower.contains("url:") {
                SourceYamlDecision::KeepExisting
            } else if !lower.contains("sink:") {
                let mut content = existing.to_string();
                if !content.ends_with('\n') {
                    content.push('\n');
                }
                let _ = write!(
                    content,
                    "{MANAGED_MARKER} (merged)\nsink:\n  url: \"{}\"\n",
                    yaml_escape(url)
                );
                SourceYamlDecision::Write { content, backup_existing: true }
            } else {
                // 已有 sink 段但没有 url：不冒险重写嵌套结构，保留原文件
                SourceYamlDecision::KeepExisting
            }
        }
    }
}

/// Linux 上 agentcookie 缺少 blocklist.yaml 时默认 allowlist-empty（不落地任何 cookie）；
/// abx 生成显式 blocklist 策略，保持“默认同步全部域名、可自行加黑名单”的行为。
#[must_use]
pub fn blocklist_yaml_template() -> String {
    format!("{MANAGED_MARKER}\nversion: 1\npolicy: blocklist\ndomains: []\n")
}

/// 生成 macOS `LaunchAgent` plist（`ProgramArguments` 必须包含 `--skip-local-storage`）。
#[must_use]
pub fn launch_agent_plist(agentcookie_path: &Path, log_path: &Path, path_env: &str) -> String {
    let args = vec![
        agentcookie_path.to_string_lossy().into_owned(),
        "source".to_string(),
        "--watch".to_string(),
        "--skip-local-storage".to_string(),
    ];
    launch_agent_with_args(LAUNCH_AGENT_LABEL, &args, log_path, path_env)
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

/// 生成 Linux sink 侧的 `systemd` user 单元。
///
/// `agentcookie_path` 为 `None`（`sink-only` 角色）时不生成 `agentcookie-sink.service`。
#[must_use]
pub fn systemd_units(
    agentcookie_path: Option<&Path>,
    abx_path: &Path,
    relay_listen: &str,
    relay_target: &str,
    path_env: &str,
) -> Vec<SystemdUnit> {
    let abx = systemd_quote(&abx_path.to_string_lossy());
    let mut units = Vec::new();
    if let Some(agentcookie) = agentcookie_path {
        let bin = systemd_quote(&agentcookie.to_string_lossy());
        units.push(SystemdUnit {
            name: UNIT_AGENTCOOKIE_SINK,
            content: format!(
                "{MANAGED_MARKER}\n\
[Unit]\n\
Description=agentcookie sink（由 abx 管理）\n\
After=network.target\n\
\n\
[Service]\n\
Type=simple\n\
WorkingDirectory=%h\n\
Environment=\"PATH={path_env}\"\n\
ExecStart={bin} sink\n\
Restart=on-failure\n\
RestartSec=3\n\
\n\
[Install]\n\
WantedBy=default.target\n"
            ),
        });
    }
    units.push(SystemdUnit {
        name: UNIT_ABX_RELAY,
        content: format!(
            "{MANAGED_MARKER}\n\
[Unit]\n\
Description=abx relay TCP 转发（由 abx 管理）\n\
After=network.target\n\
\n\
[Service]\n\
Type=simple\n\
WorkingDirectory=%h\n\
Environment=\"PATH={path_env}\"\n\
ExecStart={abx} relay --listen {relay_listen} --target {relay_target}\n\
Restart=on-failure\n\
RestartSec=3\n\
\n\
[Install]\n\
WantedBy=default.target\n"
        ),
    });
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

fn yaml_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn xml_escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use abx_core::config::Config;

    #[test]
    fn default_config_is_parseable_and_matches_defaults() {
        let text = default_config_toml();
        assert!(text.starts_with(MANAGED_MARKER));
        let config = Config::parse(&text).unwrap();
        assert_eq!(config, Config::default());
    }

    #[test]
    fn sink_template_contains_required_flags() {
        let text = sink_yaml_template("127.0.0.1:9999");
        assert!(text.contains(MANAGED_MARKER));
        assert!(text.contains("live_cdp:"));
        assert!(text.contains("enabled: false"));
        assert!(text.contains("skip_chrome_sqlite: true"));
        assert!(text.contains("addr: \"127.0.0.1:9999\""));
        assert!(text.contains("listen:\n  addr: \"127.0.0.1:9999\"\n"), "{text}");
        assert!(text.contains("live_cdp:\n  enabled: false\n"), "{text}");
    }

    #[test]
    fn source_template_keeps_yaml_indentation() {
        let text = source_yaml("http://10.66.0.5:9999", "/tmp/Cookies");
        assert!(text.contains("sink:\n  url: \"http://10.66.0.5:9999\"\n"), "{text}");
        assert!(text.contains("chrome:\n  db_path: \"/tmp/Cookies\"\n"), "{text}");
        assert!(text.contains("security:\n  shared_secret: \"\"\n"), "{text}");
    }

    #[test]
    fn merge_sink_yaml_creates_when_missing() {
        let (content, changed) = merge_sink_yaml(None, "127.0.0.1:9999");
        assert!(changed);
        assert!(content.contains("skip_chrome_sqlite: true"));
    }

    #[test]
    fn merge_sink_yaml_keeps_existing_complete_config() {
        let existing = "listen:\n  addr: \"0.0.0.0:9999\"\nlive_cdp:\n  enabled: true\nskip_chrome_sqlite: false\nshared_secret: \"s\"\n";
        let (content, changed) = merge_sink_yaml(Some(existing), "127.0.0.1:9999");
        assert!(!changed);
        assert_eq!(content, existing);
    }

    #[test]
    fn merge_sink_yaml_appends_missing_keys_and_preserves_user_fields() {
        let existing = "shared_secret: \"abc\"\n";
        let (content, changed) = merge_sink_yaml(Some(existing), "0.0.0.0:9999");
        assert!(changed);
        assert!(content.contains("shared_secret: \"abc\""));
        assert!(content.contains("live_cdp:\n  enabled: false"));
        assert!(content.contains("skip_chrome_sqlite: true"));
        assert!(content.contains("addr: \"0.0.0.0:9999\""));
        assert!(content.contains("(merged)"));
    }

    #[test]
    fn source_yaml_decisions() {
        assert_eq!(
            decide_source_yaml(None, None, "/cookies"),
            SourceYamlDecision::SkipMissingSinkUrl
        );
        match decide_source_yaml(None, Some("http://10.0.0.1:9999"), "/cookies") {
            SourceYamlDecision::Write { content, backup_existing } => {
                assert!(!backup_existing);
                assert!(content.contains("url: \"http://10.0.0.1:9999\""));
                assert!(content.contains("db_path: \"/cookies\""));
                assert!(content.contains("shared_secret"));
            }
            other => panic!("unexpected: {other:?}"),
        }
        let existing = "sink:\n  url: \"http://old:9999\"\nsecurity:\n  shared_secret: \"x\"\n";
        assert_eq!(
            decide_source_yaml(Some(existing), Some("http://new:9999"), "/cookies"),
            SourceYamlDecision::KeepExisting
        );
        assert_eq!(
            decide_source_yaml(Some(existing), None, "/cookies"),
            SourceYamlDecision::KeepExisting
        );
        // 已有文件但只有别的字段 → 合并 sink.url 并备份
        match decide_source_yaml(
            Some("security:\n  shared_secret: \"x\"\n"),
            Some("http://n:1"),
            "/c",
        ) {
            SourceYamlDecision::Write { content, backup_existing } => {
                assert!(backup_existing);
                assert!(content.contains("shared_secret: \"x\""));
                assert!(content.contains("url: \"http://n:1\""));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn plist_contains_required_keys_and_skip_local_storage() {
        let plist = launch_agent_plist(
            Path::new("/Users/me/.local/share/abx/bin/agentcookie-v1.11.0"),
            Path::new("/Users/me/.agentcookie/agentcookie-source.log"),
            "/usr/local/bin:/usr/bin",
        );
        assert!(plist.contains(PLIST_MARKER));
        assert!(plist.contains(LAUNCH_AGENT_LABEL));
        assert!(plist.contains("<string>--skip-local-storage</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n<true/>"), "{plist}");
        assert!(plist.contains("<key>SuccessfulExit</key>\n<false/>"), "{plist}");
        assert!(plist.contains("<key>ThrottleInterval</key>\n<integer>10</integer>"), "{plist}");
        assert!(plist.contains("/Users/me/.agentcookie/agentcookie-source.log"));
        assert!(plist.contains("agentcookie-v1.11.0"));
    }

    #[test]
    fn systemd_units_full_and_sink_only() {
        let abx = Path::new("/usr/local/bin/abx");
        let cookie = Path::new("/home/u/.local/share/abx/bin/agentcookie-v1.11.0");
        let units = systemd_units(Some(cookie), abx, "0.0.0.0:9999", "127.0.0.1:9999", "/usr/bin");
        let names: Vec<&str> = units.iter().map(|u| u.name).collect();
        assert_eq!(names, vec![UNIT_AGENTCOOKIE_SINK, UNIT_ABX_RELAY, UNIT_ABX_WATCH]);
        let sink = &units[0].content;
        assert!(sink.contains(MANAGED_MARKER));
        assert!(sink.contains("ExecStart=/home/u/.local/share/abx/bin/agentcookie-v1.11.0 sink"));
        let relay = &units[1].content;
        assert!(relay.contains(
            "ExecStart=/usr/local/bin/abx relay --listen 0.0.0.0:9999 --target 127.0.0.1:9999"
        ));
        let watch = &units[2].content;
        assert!(watch.contains("ExecStart=/usr/local/bin/abx watch"));
        assert!(watch.contains("WantedBy=default.target"));

        let sink_only = systemd_units(None, abx, "127.0.0.1:9999", "127.0.0.1:9999", "/usr/bin");
        let names: Vec<&str> = sink_only.iter().map(|u| u.name).collect();
        assert_eq!(names, vec![UNIT_ABX_RELAY, UNIT_ABX_WATCH]);
    }

    #[test]
    fn paths_with_spaces_are_quoted_in_systemd() {
        let units = systemd_units(
            None,
            Path::new("/Users/me/My Apps/abx"),
            "127.0.0.1:9999",
            "127.0.0.1:9999",
            "/usr/bin",
        );
        assert!(units[0].content.contains("ExecStart=\"/Users/me/My Apps/abx\" relay"));
    }

    #[test]
    fn merge_node_config_inserts_and_replaces_preserving_other_sections() {
        let node = NodeConfig {
            id: Some("mac-1".into()),
            listen: "0.0.0.0:7940".into(),
            advertise: None,
            hub: Some("10.66.0.5:7940".into()),
            token: "secret".into(),
            node_key: Some("node-key".into()),
            allowed_ports: vec![9222, 9223],
        };
        let inserted = merge_node_config("# top\n[watch]\ninterval_ms = 7000\n", &node);
        assert!(inserted.contains("# top"), "{inserted}");
        assert!(inserted.contains("interval_ms = 7000"), "{inserted}");
        assert!(inserted.starts_with(MANAGED_MARKER), "旧配置应补上管理标记: {inserted}");
        assert!(inserted.contains("allowed_ports = [9222, 9223]"), "{inserted}");
        let parsed = Config::parse(&inserted).unwrap();
        assert_eq!(parsed.node.id.as_deref(), Some("mac-1"));
        assert_eq!(parsed.node.hub.as_deref(), Some("10.66.0.5:7940"));
        assert_eq!(parsed.watch.interval_ms, 7000);

        let updated = merge_node_config(&inserted, &NodeConfig { token: "new".into(), ..node });
        let parsed = Config::parse(&updated).unwrap();
        assert_eq!(parsed.node.token, "new");
        assert_eq!(parsed.node.allowed_ports, vec![9222, 9223]);
        assert_eq!(updated.matches("[node]").count(), 1, "{updated}");
        assert_eq!(updated.matches(MANAGED_MARKER).count(), 1, "{updated}");
    }

    #[test]
    fn node_service_templates_use_hub_and_node_subcommands() {
        let abx = Path::new("/tmp/abx");
        let log = Path::new("/tmp/x.log");
        let plist = node_launch_agent_plist(false, abx, log, "/usr/bin");
        assert!(plist.contains(LAUNCH_AGENT_NODE_LABEL), "{plist}");
        assert!(plist.contains("<string>node</string>"), "{plist}");
        let hub_plist = node_launch_agent_plist(true, abx, log, "/usr/bin");
        assert!(hub_plist.contains(LAUNCH_AGENT_HUB_LABEL), "{hub_plist}");
        assert!(hub_plist.contains("<string>hub</string>"), "{hub_plist}");
        let unit = node_systemd_unit(false, abx, "/usr/bin");
        assert_eq!(unit.name, UNIT_ABX_NODE);
        assert!(unit.content.contains("ExecStart=/tmp/abx node"), "{}", unit.content);
        let hub_unit = node_systemd_unit(true, abx, "/usr/bin");
        assert_eq!(hub_unit.name, UNIT_ABX_HUB);
        assert!(hub_unit.content.contains("ExecStart=/tmp/abx hub"), "{}", hub_unit.content);
    }
}
