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
# 远程 Chrome 调试默认端口（abw --remote / --node 未指定端口时使用）\n\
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
# 节点私钥（abx init 自动生成，用于向 hub 申请加入）\n\
# node_key = \"自动生成\"\n\
# 节点网络令牌（hub 审批后自动下发写回，无需手工填写）\n\
network_token = \"\"\n\
# cookie 同步角色：source / sink / off（abx init 按平台自动配置）\n\
# cookie_sync = \"source\"\n\
# source 的转发目标节点 id；hub 表示 hub 自身\n\
cookie_target = \"hub\"\n\
# 除 remote.port 与 cookie sink 端口外额外允许转发的本地目标端口\n\
# allowed_ports = [9223]\n",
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
    let _ = writeln!(section, "network_token = {}", toml_string(&node.network_token));
    let _ = writeln!(section, "cookie_sync = {}", toml_string(node.cookie_sync.as_str()));
    let _ = writeln!(section, "cookie_target = {}", toml_string(node.cookie_target.trim()));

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

/// 由节点网络共享 token 派生 agentcookie 的 `security.shared_secret`。
///
/// 所有经 hub 批准的节点都持有同一个 `network_token`，因此无需手工复制即可在
/// source / sink / hub 之间得到一致的密钥；派生值使用独立域前缀，不直接暴露
/// 网络 token 本身。结果为 64 位 hex（满足 agentcookie >=32 字节的要求）。
#[must_use]
pub fn agentcookie_shared_secret(network_token: &str) -> String {
    let token = network_token.trim();
    if token.is_empty() {
        return String::new();
    }
    let mut input = Vec::with_capacity(token.len() + 32);
    input.extend_from_slice(b"abx-agentcookie-shared-secret-v1\0");
    input.extend_from_slice(token.as_bytes());
    crate::agentcookie::sha256_hex(&input)
}

fn yaml_leading_indent(line: &str) -> &str {
    let end = line.find(|c: char| c != ' ' && c != '\t').unwrap_or(line.len());
    &line[..end]
}

fn yaml_blank_or_comment(line: &str) -> bool {
    let trimmed = line.trim_start_matches([' ', '\t']);
    trimmed.is_empty() || trimmed.starts_with('#')
}

/// 解析顶层 YAML key（只接受列首非空白、`key:` 或 `key: value` 的行）。
fn yaml_top_key(line: &str) -> Option<&str> {
    if yaml_blank_or_comment(line) || line.starts_with([' ', '\t']) {
        return None;
    }
    let code = line.split('#').next().unwrap_or("");
    let (key, _) = code.split_once(':')?;
    let key = key.trim();
    if key.is_empty() || key.contains(char::is_whitespace) || key.starts_with('-') {
        None
    } else {
        Some(key)
    }
}

/// 解析 section 内直接子 key（忽略注释与嵌套层级）。
fn yaml_child_key(line: &str) -> Option<&str> {
    if yaml_blank_or_comment(line) || !line.starts_with([' ', '\t']) {
        return None;
    }
    let code = line.split('#').next().unwrap_or("").trim_start_matches([' ', '\t']);
    let (key, _) = code.split_once(':')?;
    let key = key.trim();
    if key.is_empty() || key.contains(char::is_whitespace) { None } else { Some(key) }
}

fn yaml_section_bounds(lines: &[&str], section: &str) -> Option<(usize, usize)> {
    let start = lines.iter().position(|line| yaml_top_key(line) == Some(section))?;
    let end = lines
        .iter()
        .enumerate()
        .skip(start + 1)
        .find(|(_, line)| !yaml_blank_or_comment(line) && !line.starts_with([' ', '\t']))
        .map_or(lines.len(), |(idx, _)| idx);
    Some((start, end))
}

fn yaml_section_indent(lines: &[&str], start: usize, end: usize) -> String {
    lines[start + 1..end]
        .iter()
        .find_map(|line| {
            if yaml_blank_or_comment(line) {
                return None;
            }
            let indent = yaml_leading_indent(line);
            (!indent.is_empty()).then(|| indent.to_string())
        })
        .unwrap_or_else(|| "  ".to_string())
}

fn has_top_level_yaml_key(content: &str, key: &str) -> bool {
    content.lines().any(|line| yaml_top_key(line) == Some(key))
}

fn ensure_managed_marker(content: &mut String) {
    if !content.trim().is_empty() && !content.contains(MANAGED_MARKER) {
        content.insert_str(0, &format!("{MANAGED_MARKER} (merged)\n"));
    }
}

fn append_yaml_block(content: &mut String, block: &str, add_marker: bool) {
    if add_marker {
        ensure_managed_marker(content);
    }
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(block);
}

/// 设置 `section.key` 的标量字符串值：替换该 section 内所有同名重复键并保留缩进；
/// 不存在时按 section 已有子项缩进插入，而不是盲目追加到文件末尾。
fn set_yaml_section_scalar(content: &str, section: &str, key: &str, value: &str) -> (String, bool) {
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    let Some((start, end)) = yaml_section_bounds(&lines, section) else {
        let mut out = content.to_string();
        append_yaml_block(
            &mut out,
            &format!("{section}:\n  {key}: \"{}\"\n", yaml_escape(value)),
            false,
        );
        let changed = out != content;
        return (out, changed);
    };
    let direct_indent = yaml_section_indent(&lines, start, end);
    let matches: Vec<usize> = (start + 1..end)
        .filter(|&idx| {
            yaml_child_key(lines[idx]) == Some(key)
                && yaml_leading_indent(lines[idx]) == direct_indent
        })
        .collect();
    let mut out = String::new();
    if let Some(&first) = matches.first() {
        let new_line =
            format!("{}{key}: \"{}\"", yaml_leading_indent(lines[first]), yaml_escape(value));
        for (idx, line) in lines.iter().enumerate() {
            if idx == first {
                out.push_str(&new_line);
                if line.ends_with('\n') {
                    out.push('\n');
                }
            } else if !matches.contains(&idx) {
                out.push_str(line);
            }
        }
    } else {
        let new_line = format!("{direct_indent}{key}: \"{}\"\n", yaml_escape(value));
        for (idx, line) in lines.iter().enumerate() {
            if idx == end {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&new_line);
            }
            out.push_str(line);
        }
        if end == lines.len() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&new_line);
        }
    }
    let changed = out != content;
    (out, changed)
}

/// 将 YAML 中 `security.shared_secret` 设置为 `secret`，保留其余字段与注释。
fn set_yaml_shared_secret(content: &str, secret: &str) -> (String, bool) {
    if has_top_level_yaml_key(content, "security") {
        return set_yaml_section_scalar(content, "security", "shared_secret", secret);
    }
    let mut out = content.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    ensure_managed_marker(&mut out);
    let _ = writeln!(out, "security:\n  shared_secret: \"{}\"", yaml_escape(secret));
    (out, true)
}

/// 新建 sink.yaml 的模板（含 `live_cdp.enabled: false`、`skip_chrome_sqlite: true` 与 `security.shared_secret`）。
#[must_use]
pub fn sink_yaml_template(listen_addr: &str, shared_secret: &str) -> String {
    format!(
        "{MANAGED_MARKER}\n\
# agentcookie sink 配置（由 abx 生成；security.shared_secret 由节点网络共享 token 自动派生）\n\
listen:\n  addr: \"{listen_addr}\"\n\
live_cdp:\n  enabled: false\n\
skip_chrome_sqlite: true\n\
security:\n  shared_secret: \"{secret}\"\n",
        secret = yaml_escape(shared_secret)
    )
}

/// 合并已有 sink.yaml：强制回环监听、补齐关键项并同步 `security.shared_secret`，保留其他用户字段。
///
/// 返回 `(合并后内容, 是否有改动)`；`existing` 为 `None` 时直接生成模板。
#[must_use]
pub fn merge_sink_yaml(
    existing: Option<&str>,
    listen_addr: &str,
    shared_secret: &str,
) -> (String, bool) {
    let Some(existing) = existing.filter(|text| !text.trim().is_empty()) else {
        return (sink_yaml_template(listen_addr, shared_secret), true);
    };
    let mut merged = existing.to_string();
    // 强制把 listen.addr 收敛到指定的回环地址，避免旧配置继续监听 0.0.0.0。
    if has_top_level_yaml_key(&merged, "listen") {
        let (out, _) = set_yaml_section_scalar(&merged, "listen", "addr", listen_addr);
        merged = out;
    } else {
        append_yaml_block(
            &mut merged,
            &format!("listen:\n  addr: \"{}\"\n", yaml_escape(listen_addr)),
            false,
        );
    }
    if !has_top_level_yaml_key(&merged, "live_cdp") {
        append_yaml_block(&mut merged, "live_cdp:\n  enabled: false\n", true);
    }
    if !has_top_level_yaml_key(&merged, "skip_chrome_sqlite") {
        append_yaml_block(&mut merged, "skip_chrome_sqlite: true\n", true);
    }
    let (with_secret, _) = set_yaml_shared_secret(&merged, shared_secret);
    merged = with_secret;
    let changed = merged != existing;
    (merged, changed)
}

/// 生成 source.yaml 模板（`sink.url` 与 `security.shared_secret` 均由 abx 写入）。
#[must_use]
pub fn source_yaml(sink_url: &str, chrome_db_path: &str, shared_secret: &str) -> String {
    format!(
        "{MANAGED_MARKER}\n\
# agentcookie source 配置（由 abx 生成；security.shared_secret 由节点网络共享 token 自动派生）\n\
sink:\n  url: \"{}\"\n\
chrome:\n  db_path: \"{}\"\n\
security:\n  shared_secret: \"{}\"\n",
        yaml_escape(sink_url),
        yaml_escape(chrome_db_path),
        yaml_escape(shared_secret)
    )
}

/// 合并 `source.yaml`：把 `sink.url` 指向本地节点网络转发入口，并同步 `security.shared_secret`；保留其他字段。
///
/// 返回 `(文件内容, 是否有改动)`；`existing` 为 `None` 时生成模板。
#[must_use]
pub fn merge_source_yaml(
    existing: Option<&str>,
    sink_url: &str,
    chrome_db_path: &str,
    shared_secret: &str,
) -> (String, bool) {
    let Some(existing) = existing.filter(|text| !text.trim().is_empty()) else {
        return (source_yaml(sink_url, chrome_db_path, shared_secret), true);
    };
    let mut merged = existing.to_string();
    if has_top_level_yaml_key(&merged, "sink") {
        let (out, _) = set_yaml_section_scalar(&merged, "sink", "url", sink_url);
        merged = out;
    } else {
        append_yaml_block(
            &mut merged,
            &format!("sink:\n  url: \"{}\"\n", yaml_escape(sink_url)),
            true,
        );
    }
    if !has_top_level_yaml_key(&merged, "chrome") {
        append_yaml_block(
            &mut merged,
            &format!("chrome:\n  db_path: \"{}\"\n", yaml_escape(chrome_db_path)),
            true,
        );
    }
    let (with_secret, _) = set_yaml_shared_secret(&merged, shared_secret);
    merged = with_secret;
    let changed = merged != existing;
    if changed { (merged, true) } else { (existing.to_string(), false) }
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

/// 生成 agentcookie sink 常驻服务的 macOS `LaunchAgent` plist。
#[must_use]
pub fn sink_launch_agent_plist(agentcookie_path: &Path, log_path: &Path, path_env: &str) -> String {
    let args = vec![agentcookie_path.to_string_lossy().into_owned(), "sink".to_string()];
    launch_agent_with_args(LAUNCH_AGENT_SINK_LABEL, &args, log_path, path_env)
}

/// 生成 `abx watch` 常驻服务的 macOS `LaunchAgent` plist。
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

/// 生成 Linux cookie 侧 `systemd` user 单元（sink + watch）。
///
/// `agentcookie_path` 为 `None` 时只生成 watch 单元。
#[must_use]
pub fn systemd_units(
    agentcookie_path: Option<&Path>,
    abx_path: &Path,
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
    fn shared_secret_is_derived_deterministically_from_network_token() {
        assert_eq!(agentcookie_shared_secret(""), "");
        assert_eq!(agentcookie_shared_secret("   "), "");
        let first = agentcookie_shared_secret("token-a");
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(first, "token-a");
        assert_eq!(first, agentcookie_shared_secret("token-a"));
        assert_ne!(first, agentcookie_shared_secret("token-b"));
    }

    #[test]
    fn sink_template_contains_required_flags() {
        let text = sink_yaml_template("127.0.0.1:9999", "abc123");
        assert!(text.contains(MANAGED_MARKER));
        assert!(text.contains("live_cdp:"));
        assert!(text.contains("enabled: false"));
        assert!(text.contains("skip_chrome_sqlite: true"));
        assert!(text.contains("addr: \"127.0.0.1:9999\""));
        assert!(text.contains("listen:\n  addr: \"127.0.0.1:9999\"\n"), "{text}");
        assert!(text.contains("live_cdp:\n  enabled: false\n"), "{text}");
        assert!(text.contains("security:\n  shared_secret: \"abc123\"\n"), "{text}");
    }

    #[test]
    fn source_template_keeps_yaml_indentation() {
        let text = source_yaml("http://10.66.0.5:9999", "/tmp/Cookies", "sec42");
        assert!(text.contains("sink:\n  url: \"http://10.66.0.5:9999\"\n"), "{text}");
        assert!(text.contains("chrome:\n  db_path: \"/tmp/Cookies\"\n"), "{text}");
        assert!(text.contains("security:\n  shared_secret: \"sec42\"\n"), "{text}");
    }

    #[test]
    fn merge_sink_yaml_creates_when_missing() {
        let (content, changed) = merge_sink_yaml(None, "127.0.0.1:9999", "sec");
        assert!(changed);
        assert!(content.contains("skip_chrome_sqlite: true"));
        assert!(content.contains("shared_secret: \"sec\""));
    }

    #[test]
    fn merge_sink_yaml_keeps_existing_complete_config() {
        let existing = "listen:\n  addr: \"127.0.0.1:9998\"\nlive_cdp:\n  enabled: true\nskip_chrome_sqlite: false\nsecurity:\n  shared_secret: \"s\"\n";
        let (content, changed) = merge_sink_yaml(Some(existing), "127.0.0.1:9998", "s");
        assert!(!changed);
        assert_eq!(content, existing);
    }

    #[test]
    fn merge_sink_yaml_appends_missing_keys_and_updates_secret() {
        let existing = "shared_secret: \"abc\"\n";
        let (content, changed) = merge_sink_yaml(Some(existing), "0.0.0.0:9999", "derived");
        assert!(changed);
        assert!(content.contains("shared_secret: \"abc\""));
        assert!(content.contains("security:\n  shared_secret: \"derived\"\n"), "{content}");
        assert!(content.contains("live_cdp:\n  enabled: false"), "{content}");
        assert!(content.contains("skip_chrome_sqlite: true"), "{content}");
        assert!(content.contains("listen:\n  addr: \"0.0.0.0:9999\"\n"), "{content}");
        assert!(content.contains("(merged)"));

        let with_security = "security:\n  shared_secret: \"old\"\n  extra: 1\nlisten:\n  addr: \"127.0.0.1:9998\"\nlive_cdp:\n  enabled: false\nskip_chrome_sqlite: true\n";
        let (updated, changed) =
            merge_sink_yaml(Some(with_security), "127.0.0.1:9998", "new-secret");
        assert!(changed);
        assert!(
            updated.contains("security:\n  shared_secret: \"new-secret\"\n  extra: 1\n"),
            "{updated}"
        );
        assert!(!updated.contains("\"old\""));
    }

    #[test]
    fn merge_source_yaml_creates_and_updates_sink_url_and_secret() {
        let (content, changed) =
            merge_source_yaml(None, "http://127.0.0.1:9999", "/cookies", "sec");
        assert!(changed);
        assert!(content.contains("url: \"http://127.0.0.1:9999\""));
        assert!(content.contains("db_path: \"/cookies\""));
        assert!(content.contains("security:\n  shared_secret: \"sec\"\n"), "{content}");

        let existing = "sink:\n  url: \"http://old:9999\"\nsecurity:\n  shared_secret: \"x\"\n";
        let (updated, changed) =
            merge_source_yaml(Some(existing), "http://127.0.0.1:9999", "/cookies", "x");
        assert!(changed);
        assert!(updated.contains("url: \"http://127.0.0.1:9999\""), "{updated}");
        assert!(!updated.contains("http://old:9999"), "{updated}");
        assert!(updated.contains("shared_secret: \"x\""), "{updated}");
        let (same, changed) =
            merge_source_yaml(Some(&updated), "http://127.0.0.1:9999", "/cookies", "x");
        assert!(!changed);
        assert_eq!(same, updated);

        let (rotated, changed) =
            merge_source_yaml(Some(&updated), "http://127.0.0.1:9999", "/cookies", "y");
        assert!(changed);
        assert!(rotated.contains("security:\n  shared_secret: \"y\"\n"), "{rotated}");

        let (merged, changed) = merge_source_yaml(
            Some("security:\n  shared_secret: \"x\"\n"),
            "http://127.0.0.1:9999",
            "/c",
            "x",
        );
        assert!(changed);
        assert!(merged.contains("shared_secret: \"x\""));
        assert!(merged.contains("url: \"http://127.0.0.1:9999\""));
    }

    #[test]
    fn merge_yaml_inserts_missing_child_keys_inside_sections_with_custom_indent() {
        let sink_existing = "listen:\n  # keep\n  extra: 1\nlive_cdp:\n  enabled: true\nskip_chrome_sqlite: false\nsecurity:\n    shared_secret: \"old\"\n";
        let (sink, changed) = merge_sink_yaml(Some(sink_existing), "127.0.0.1:9998", "new");
        assert!(changed);
        assert!(
            sink.contains("listen:\n  # keep\n  extra: 1\n  addr: \"127.0.0.1:9998\"\n"),
            "{sink}"
        );
        assert!(sink.contains("security:\n    shared_secret: \"new\"\n"), "{sink}");

        let source_existing =
            "sink:\n  headers:\n    X-Test: 1\nsecurity: # comment\n\tother: true\n";
        let (source, changed) =
            merge_source_yaml(Some(source_existing), "http://127.0.0.1:9999", "/cookies", "sec");
        assert!(changed);
        let url_pos = source.find("  url: \"http://127.0.0.1:9999\"").unwrap();
        let security_pos = source.find("security: # comment").unwrap();
        assert!(url_pos < security_pos, "url 应插入 sink 段内而不是文件末尾:\n{source}");
        assert!(source.contains("\tother: true\n\tshared_secret: \"sec\"\n"), "{source}");
    }

    #[test]
    fn set_yaml_shared_secret_deduplicates_and_handles_comment_header() {
        let existing =
            "security: # note\n  shared_secret: \"a\"\n  shared_secret: \"b\"\n  keep: 1\n";
        let (updated, changed) = set_yaml_shared_secret(existing, "final");
        assert!(changed);
        assert_eq!(updated.matches("shared_secret:").count(), 1, "{updated}");
        assert!(
            updated.contains("security: # note\n  shared_secret: \"final\"\n  keep: 1\n"),
            "{updated}"
        );
        assert!(!updated.contains("\"a\""));
        assert!(!updated.contains("\"b\""));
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
    fn systemd_units_sink_and_watch() {
        let abx = Path::new("/usr/local/bin/abx");
        let cookie = Path::new("/home/u/.local/share/abx/bin/agentcookie-v1.11.0");
        let units = systemd_units(Some(cookie), abx, "/usr/bin");
        let names: Vec<&str> = units.iter().map(|u| u.name).collect();
        assert_eq!(names, vec![UNIT_AGENTCOOKIE_SINK, UNIT_ABX_WATCH]);
        let sink = &units[0].content;
        assert!(sink.contains(MANAGED_MARKER));
        assert!(sink.contains("ExecStart=/home/u/.local/share/abx/bin/agentcookie-v1.11.0 sink"));
        let watch = &units[1].content;
        assert!(watch.contains("ExecStart=/usr/local/bin/abx watch"));
        assert!(watch.contains("WantedBy=default.target"));

        let watch_only = systemd_units(None, abx, "/usr/bin");
        let names: Vec<&str> = watch_only.iter().map(|u| u.name).collect();
        assert_eq!(names, vec![UNIT_ABX_WATCH]);
    }

    #[test]
    fn paths_with_spaces_are_quoted_in_systemd() {
        let units = systemd_units(None, Path::new("/Users/me/My Apps/abx"), "/usr/bin");
        assert!(units[0].content.contains("ExecStart=\"/Users/me/My Apps/abx\" watch"));
    }

    #[test]
    fn merge_node_config_inserts_and_replaces_preserving_other_sections() {
        let node = NodeConfig {
            id: Some("mac-1".into()),
            listen: "0.0.0.0:7940".into(),
            advertise: None,
            hub: Some("10.66.0.5:7940".into()),
            network_token: "secret".into(),
            node_key: Some("node-key".into()),
            cookie_sync: abx_core::config::CookieSyncMode::Source,
            cookie_target: "hub".into(),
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

        let updated =
            merge_node_config(&inserted, &NodeConfig { network_token: "new".into(), ..node });
        let parsed = Config::parse(&updated).unwrap();
        assert_eq!(parsed.node.network_token, "new");
        assert_eq!(parsed.node.cookie_sync, abx_core::config::CookieSyncMode::Source);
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
