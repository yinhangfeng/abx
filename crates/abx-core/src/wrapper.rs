//! `abw`（agent-browser wrapper）的参数解析与参数拼装（纯逻辑，无 IO）。

use std::fmt;

use thiserror::Error;

use crate::net::HostPort;
use crate::registry::SessionKind;

/// `--no-cookie-sync` 长选项。
pub const FLAG_NO_COOKIE_SYNC: &str = "--no-cookie-sync";
/// `--strict-cookie-sync` 长选项。
pub const FLAG_STRICT_COOKIE_SYNC: &str = "--strict-cookie-sync";
/// `--session-scope` 长选项：未显式指定 session 时按作用域（worktree/cwd/git-root）自动生成并注入 session id。
pub const FLAG_SESSION_SCOPE: &str = "--session-scope";
/// agent-browser 的 `--profile` 选项：`node:<source-uid>` 由 abw 消费，其余取值原样透传。
pub const FLAG_PROFILE: &str = "--profile";
/// `--remote` 长选项。
pub const FLAG_REMOTE: &str = "--remote";
/// `--node` 长选项：经 abx 节点网络连接远端节点 Chrome。
pub const FLAG_NODE: &str = "--node";
/// agent-browser 的显式 state 选项。
pub const FLAG_STATE: &str = "--state";
/// agent-browser 的 CDP 选项。
pub const FLAG_CDP: &str = "--cdp";
/// agent-browser 的自动连接选项。
pub const FLAG_AUTO_CONNECT: &str = "--auto-connect";
/// agent-browser 的 session 选项。
pub const FLAG_SESSION: &str = "--session";

/// 解析 `abw` 参数时的错误（CLI 以退出码 2 处理）。
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum WrapperError {
    /// `--remote` 的取值非法。
    #[error("无效的 --remote 取值 `{0}`（需要端口号、host:port，或省略以使用默认端口）")]
    InvalidRemote(String),
    /// `--node` 的取值非法。
    #[error("无效的 --node 取值 `{0}`（需要 node_id 或 node_id:port）")]
    InvalidNode(String),
    /// 旧的 `--cookie-source` 选项已移除。
    #[error(
        "`--cookie-source` 已移除；请改用 `--state node:<source-uid>`（一次性快照）或 `--profile node:<source-uid>`（持久托管 profile）；本机 Chrome profile 直接使用 `--profile <name|path>`"
    )]
    RemovedCookieSource,
    /// `--state node:<source-uid>` / `--profile node:<source-uid>` 的取值非法。
    #[error(
        "无效的节点 Cookie 参数 `{0}`（需要 `--state node:<source-uid>` 或 `--profile node:<source-uid>`；source uid 仅允许字母、数字、-、_、.，不能以 . 或 - 开头，长度不超过 64，且不能为 default；本机 Chrome profile 请使用原生 --profile <name|path> 或原生 --state <path>）"
    )]
    InvalidNodeSelection(String),
    /// `--session-scope` 缺少取值。
    #[error("--session-scope 缺少取值（可选 worktree、cwd、git-root、off）")]
    MissingSessionScope,
    /// `--session-scope` 的取值非法。
    #[error("无效的 --session-scope 取值 `{0}`（可选 worktree、cwd、git-root、off）")]
    InvalidSessionScope(String),
    /// 多个 abw 扩展参数组合冲突。
    #[error("{0}")]
    ConflictingFlags(String),
}

/// `abw` 的节点 Cookie 命名空间：`--state node:<uid>` 与 `--profile node:<uid>`。
pub struct NodeNamespace;

impl NodeNamespace {
    /// 远端节点命名空间前缀。
    pub const PREFIX: &'static str = "node:";

    /// 判断一个取值是否属于 abw 的远端节点命名空间。
    #[must_use]
    pub fn is_namespaced(raw: &str) -> bool {
        raw.trim().starts_with(Self::PREFIX)
    }

    /// 解析 `node:<source-uid>` 中的 source uid。
    ///
    /// # Errors
    ///
    /// 缺少 `node:` 前缀或 uid 不符合 [`is_valid_source_uid`] 时返回错误。
    pub fn parse_uid(raw: &str) -> Result<String, WrapperError> {
        let value = raw.trim();
        let Some(uid) = value.strip_prefix(Self::PREFIX) else {
            return Err(WrapperError::InvalidNodeSelection(raw.to_string()));
        };
        if !is_valid_source_uid(uid) {
            return Err(WrapperError::InvalidNodeSelection(raw.to_string()));
        }
        Ok(uid.to_string())
    }
}

/// 校验 source uid 可作为稳定的 source key 与路径片段。
#[must_use]
pub fn is_valid_source_uid(uid: &str) -> bool {
    !uid.is_empty()
        && uid.len() <= 64
        && uid != "default"
        && !uid.starts_with('.')
        && !uid.starts_with('-')
        && uid.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// 记录一次节点选择器取值；重复指定不同 uid 时报冲突。
fn record_node_selector(
    slot: &mut Option<String>,
    flag: &str,
    uid: String,
) -> Result<(), WrapperError> {
    if slot.as_deref().is_some_and(|prev| prev != uid) {
        return Err(WrapperError::ConflictingFlags(format!(
            "不能重复指定不同的 {flag} node:<source-uid>"
        )));
    }
    *slot = Some(uid);
    Ok(())
}

/// `--node` 的取值：节点 id + 可选远端 Chrome 端口。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSpec {
    /// 可选的 hub 名称（通过 `hub/node_id` 指定，多 hub 时必须指定）。
    pub hub: Option<String>,
    /// 目标 node id。
    pub node_id: String,
    /// 目标节点上的 Chrome 调试端口（缺省使用配置 `remote.port`）。
    pub port: Option<u16>,
}

impl NodeSpec {
    /// 解析 `[hub/]node_id` 或 `[hub/]node_id:port`。
    ///
    /// # Errors
    ///
    /// hub 名称、node id 为空或端口非法时返回 [`WrapperError::InvalidNode`]。
    pub fn parse(raw: &str) -> Result<Self, WrapperError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(WrapperError::InvalidNode(raw.to_string()));
        }
        let (hub, rest) = match trimmed.split_once('/') {
            Some((hub, rest)) => {
                if hub.is_empty()
                    || rest.is_empty()
                    || rest.contains('/')
                    || !is_valid_hub_selector(hub)
                {
                    return Err(WrapperError::InvalidNode(raw.to_string()));
                }
                (Some(hub.to_string()), rest)
            }
            None => (None, trimmed),
        };
        let (id, port) = match rest.split_once(':') {
            Some((id, port_text)) => {
                if id.contains(':') || port_text.is_empty() || port_text.contains(':') {
                    return Err(WrapperError::InvalidNode(raw.to_string()));
                }
                let port = port_text
                    .bytes()
                    .all(|b| b.is_ascii_digit())
                    .then(|| port_text.parse::<u16>().ok())
                    .flatten()
                    .filter(|p| *p != 0)
                    .ok_or_else(|| WrapperError::InvalidNode(raw.to_string()))?;
                (id, Some(port))
            }
            None => (rest, None),
        };
        if !is_valid_node_id(id) {
            return Err(WrapperError::InvalidNode(raw.to_string()));
        }
        Ok(Self { hub, node_id: id.to_string(), port })
    }

    /// 返回目标端口：显式端口优先，否则使用默认端口。
    #[must_use]
    pub fn port_or(&self, default_port: u16) -> u16 {
        self.port.unwrap_or(default_port)
    }
}

/// 节点 id 只允许 ASCII 字母/数字与 `-`、`_`、`.`，且不能以 `-` 开头（避免把选项当成 id）。
fn is_valid_node_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_valid_hub_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[must_use]
pub fn is_valid_hub_selector(value: &str) -> bool {
    is_valid_hub_name(value) || (value.contains(':') && HostPort::parse(value).is_ok())
}

/// `--remote` 的取值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteSpec {
    /// 裸 `--remote`：使用默认端口。
    Default,
    /// 纯端口号：`--remote 9222`。
    Port(u16),
    /// `host:port`：`--remote 127.0.0.1:9222`。
    HostPort(HostPort),
    /// Chrome 144+ 的浏览器级 WebSocket 端点：`ws://127.0.0.1:<本地转发端口><path>`。
    /// 由 `abw` 在读取目标节点/本机 `DevToolsActivePort` 后内部构造，不来自命令行解析。
    ChromeWs {
        /// 本地端口（直连时是 Chrome 端口，`--node` 时是本地转发端口）。
        port: u16,
        /// `/devtools/browser/<uuid>` 路径。
        path: String,
    },
}

impl RemoteSpec {
    /// 展开为传给 agent-browser 的参数（`--cdp <value> --pin-tab`）。
    ///
    /// `host:port` 展开为 `http://host:port`（agent-browser 的 `--cdp` 不接受裸 `host:port`）。
    #[must_use]
    pub fn expand(&self, default_port: u16) -> Vec<String> {
        let cdp = match self {
            Self::Default => default_port.to_string(),
            Self::Port(port) => port.to_string(),
            Self::HostPort(hp) => format!("http://{hp}"),
            Self::ChromeWs { port, path } => format!("ws://127.0.0.1:{port}{path}"),
        };
        vec![FLAG_CDP.to_string(), cdp, "--pin-tab".to_string()]
    }
}

/// `--session-scope` 的取值：开启自动 session 推导时的作用域；`off` 表示显式关闭。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionScope {
    /// 按当前 git worktree 生成（非 git 目录按 agent-browser 的 worktree 逻辑回退为 cwd 哈希）。
    Worktree,
    /// 按当前工作目录生成。
    Cwd,
    /// 按当前 git 仓库根生成（非 git 目录会由 agent-browser 报错，abw 告警并回退默认 session）。
    GitRoot,
    /// 关闭自动 session 推导（用于覆盖环境变量）。
    Off,
}

impl SessionScope {
    /// 解析取值（不区分大小写，忽略首尾空白）。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "worktree" => Some(Self::Worktree),
            "cwd" => Some(Self::Cwd),
            "git-root" => Some(Self::GitRoot),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// 传给 `agent-browser session id --scope` 的作用域名。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::Cwd => "cwd",
            Self::GitRoot => "git-root",
            Self::Off => "off",
        }
    }

    /// 自动生成 session id 时使用的 `--prefix`。
    #[must_use]
    pub fn session_prefix(self) -> String {
        format!("abw-{}", self.as_str())
    }
}

/// 解析后的 `abw` 参数：wrapper 自身选项与要透传给 agent-browser 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WrapperArgs {
    /// 是否出现 `--no-cookie-sync`。
    pub no_cookie_sync: bool,
    /// 是否出现 `--strict-cookie-sync`。
    pub strict_cookie_sync: bool,
    /// `--session-scope` 的取值（未出现为 `None`；CLI 优先级高于 `ABX_SESSION_SCOPE`）。
    pub session_scope: Option<SessionScope>,
    /// `--remote` 的取值（未出现为 `None`）。
    pub remote: Option<RemoteSpec>,
    /// `--node` 的取值（未出现为 `None`）。
    pub node: Option<NodeSpec>,
    /// `--state node:<source-uid>` 的取值（未出现为 `None`）。
    pub state_node: Option<String>,
    /// `--profile node:<source-uid>` 的取值（未出现为 `None`）。
    pub profile_node: Option<String>,
    /// 透传给 agent-browser 的参数（已去掉 `--` 分隔符）。
    pub pass: Vec<String>,
}

impl WrapperArgs {
    /// 是否显式指定了任一节点 Cookie 选择器。
    #[must_use]
    pub fn has_node_selector(&self) -> bool {
        self.state_node.is_some() || self.profile_node.is_some()
    }

    /// 显式指定的节点 source uid。
    #[must_use]
    pub fn node_source(&self) -> Option<&str> {
        self.state_node.as_deref().or(self.profile_node.as_deref())
    }
}

/// 手工解析 `abw` 参数（不用 clap，因为 `--remote` 的取值可选且需区分 `open` 这类子命令）。
///
/// 规则：
/// - `--` 之后的所有参数原样透传；
/// - `--no-cookie-sync`、`--strict-cookie-sync`、`--session-scope <scope>`、
///   `--state node:<source-uid>`、`--profile node:<source-uid>`、`--remote[=value]`、`--node <spec>`
///   被 abw 消费；其他 `--state <path>` / `--profile <name|path>` 原样透传；
/// - `--remote` 后紧跟的 token 只有看起来像端口（纯数字）或 `host:port` 时才作为取值，
///   否则视为裸 `--remote` 并把该 token 留给 agent-browser；
/// - 其余参数保持顺序透传；
/// - 外部浏览器目标与 Cookie 参数互斥，冲突在解析结束时直接拒绝。
///
/// # Errors
///
/// 参数取值非法或组合冲突时返回 [`WrapperError`]。
#[allow(
    clippy::too_many_lines,
    reason = "参数解析集中处理完整 CLI 契约与互斥组合，拆散反而增加跨函数状态"
)]
pub fn parse_args(argv: &[String]) -> Result<WrapperArgs, WrapperError> {
    let mut parsed = WrapperArgs::default();
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--" {
            // 保留 `--` 分隔符，确保后续以 `-` 开头的参数在 agent-browser 侧仍被当作位置参数
            if i + 1 < argv.len() {
                parsed.pass.extend(argv[i..].iter().cloned());
            }
            break;
        }
        if arg == "--cookie-source" || arg.starts_with("--cookie-source=") {
            return Err(WrapperError::RemovedCookieSource);
        }
        if arg == FLAG_NO_COOKIE_SYNC {
            parsed.no_cookie_sync = true;
        } else if arg == FLAG_STRICT_COOKIE_SYNC {
            parsed.strict_cookie_sync = true;
        } else if arg == FLAG_SESSION_SCOPE {
            let Some(next) =
                argv.get(i + 1).filter(|value| !value.starts_with('-') && !value.trim().is_empty())
            else {
                return Err(WrapperError::MissingSessionScope);
            };
            parsed.session_scope = Some(
                SessionScope::parse(next)
                    .ok_or_else(|| WrapperError::InvalidSessionScope(next.clone()))?,
            );
            i += 2;
            continue;
        } else if let Some(value) = arg.strip_prefix("--session-scope=") {
            if value.trim().is_empty() {
                return Err(WrapperError::MissingSessionScope);
            }
            parsed.session_scope = Some(
                SessionScope::parse(value)
                    .ok_or_else(|| WrapperError::InvalidSessionScope(value.to_string()))?,
            );
        } else if arg == FLAG_STATE
            && let Some(next) = argv.get(i + 1)
            && NodeNamespace::is_namespaced(next)
        {
            let uid = NodeNamespace::parse_uid(next)?;
            record_node_selector(&mut parsed.state_node, FLAG_STATE, uid)?;
            i += 2;
            continue;
        } else if let Some(value) = arg.strip_prefix("--state=")
            && NodeNamespace::is_namespaced(value)
        {
            let uid = NodeNamespace::parse_uid(value)?;
            record_node_selector(&mut parsed.state_node, FLAG_STATE, uid)?;
        } else if arg == FLAG_PROFILE
            && let Some(next) = argv.get(i + 1)
            && NodeNamespace::is_namespaced(next)
        {
            let uid = NodeNamespace::parse_uid(next)?;
            record_node_selector(&mut parsed.profile_node, FLAG_PROFILE, uid)?;
            i += 2;
            continue;
        } else if let Some(value) = arg.strip_prefix("--profile=")
            && NodeNamespace::is_namespaced(value)
        {
            let uid = NodeNamespace::parse_uid(value)?;
            record_node_selector(&mut parsed.profile_node, FLAG_PROFILE, uid)?;
        } else if arg == FLAG_NODE {
            let Some(next) = argv.get(i + 1) else {
                return Err(WrapperError::InvalidNode(String::new()));
            };
            if next.starts_with('-') {
                return Err(WrapperError::InvalidNode(next.clone()));
            }
            parsed.node = Some(NodeSpec::parse(next)?);
            i += 2;
            continue;
        } else if let Some(value) = arg.strip_prefix("--node=") {
            parsed.node = Some(NodeSpec::parse(value)?);
        } else if arg == FLAG_REMOTE {
            if let Some(next) = argv.get(i + 1)
                && looks_like_remote_spec(next)
            {
                parsed.remote = Some(parse_remote(next)?);
                i += 2;
                continue;
            }
            parsed.remote = Some(RemoteSpec::Default);
        } else if let Some(value) = arg.strip_prefix("--remote=") {
            parsed.remote =
                Some(if value.is_empty() { RemoteSpec::Default } else { parse_remote(value)? });
        } else {
            parsed.pass.push(argv[i].clone());
        }
        i += 1;
    }
    validate_cli_conflicts(&parsed)?;
    Ok(parsed)
}

/// 校验 CLI 扩展参数的组合冲突（环境变量不在此层处理）。
fn validate_cli_conflicts(parsed: &WrapperArgs) -> Result<(), WrapperError> {
    let has_cdp = has_flag(&parsed.pass, FLAG_CDP);
    let has_auto = has_flag(&parsed.pass, FLAG_AUTO_CONNECT);
    let has_pin_tab = has_flag(&parsed.pass, "--pin-tab");
    if parsed.node.is_some() {
        if parsed.remote.is_some() {
            return Err(WrapperError::ConflictingFlags(
                "--node 不能与 --remote 同时使用".to_string(),
            ));
        }
        if has_cdp {
            return Err(WrapperError::ConflictingFlags(
                "--node 不能与 --cdp 同时使用（--node 会展开为 --cdp <本地端口>）".to_string(),
            ));
        }
        if has_auto {
            return Err(WrapperError::ConflictingFlags(
                "--node 不能与 --auto-connect 同时使用".to_string(),
            ));
        }
        if has_pin_tab {
            return Err(WrapperError::ConflictingFlags(
                "--node 不能与 --pin-tab 同时使用（--node 会展开为 --pin-tab）".to_string(),
            ));
        }
    }
    if parsed.remote.is_some() {
        if has_cdp {
            return Err(WrapperError::ConflictingFlags(
                "--remote 不能与 --cdp 同时使用（--remote 会展开为 --cdp）".to_string(),
            ));
        }
        if has_auto {
            return Err(WrapperError::ConflictingFlags(
                "--remote 不能与 --auto-connect 同时使用".to_string(),
            ));
        }
        if has_pin_tab {
            return Err(WrapperError::ConflictingFlags(
                "--remote 不能与 --pin-tab 同时使用（--remote 会展开为 --pin-tab）".to_string(),
            ));
        }
    }
    if has_cdp && has_auto {
        return Err(WrapperError::ConflictingFlags(
            "--cdp 不能与 --auto-connect 同时使用".to_string(),
        ));
    }
    if parsed.no_cookie_sync && parsed.strict_cookie_sync {
        return Err(WrapperError::ConflictingFlags(
            "--no-cookie-sync 与 --strict-cookie-sync 不能同时使用".to_string(),
        ));
    }
    if parsed.state_node.is_some() && parsed.profile_node.is_some() {
        return Err(WrapperError::ConflictingFlags(
            "--state node:<source-uid> 与 --profile node:<source-uid> 不能同时使用".to_string(),
        ));
    }
    let has_node_selector = parsed.has_node_selector();
    if parsed.no_cookie_sync && has_node_selector {
        return Err(WrapperError::ConflictingFlags(
            "--no-cookie-sync 与 --state node:<source-uid> / --profile node:<source-uid> 不能同时使用"
                .to_string(),
        ));
    }
    if has_node_selector && has_flag(&parsed.pass, FLAG_PROFILE) {
        return Err(WrapperError::ConflictingFlags(
            "节点 Cookie 参数（--state node:<source-uid> / --profile node:<source-uid>）不能与原生 --profile <name|path> 同时使用"
                .to_string(),
        ));
    }
    if has_node_selector && has_flag(&parsed.pass, FLAG_STATE) {
        return Err(WrapperError::ConflictingFlags(
            "节点 Cookie 参数（--state node:<source-uid> / --profile node:<source-uid>）不能与显式原生 --state <path> 同时使用"
                .to_string(),
        ));
    }
    let external = parsed.remote.is_some() || parsed.node.is_some() || has_cdp || has_auto;
    let has_cookie_flags = parsed.no_cookie_sync || parsed.strict_cookie_sync || has_node_selector;
    if external && has_cookie_flags {
        return Err(WrapperError::ConflictingFlags(
            "外部浏览器目标（--remote/--node/--cdp/--auto-connect）不能与 Cookie 参数（--state node:<source-uid>/--profile node:<source-uid>/--no-cookie-sync/--strict-cookie-sync）同时使用".to_string(),
        ));
    }
    if has_flag(&parsed.pass, FLAG_STATE) && has_cookie_flags {
        return Err(WrapperError::ConflictingFlags(
            "显式 --state 不能与 Cookie 参数（--state node:<source-uid>/--profile node:<source-uid>/--no-cookie-sync/--strict-cookie-sync）同时使用".to_string(),
        ));
    }
    Ok(())
}

/// 环境变量 `AGENT_BROWSER_STATE` 与 CLI Cookie 参数的冲突校验。
///
/// # Errors
///
/// 设置了 `AGENT_BROWSER_STATE` 且同时出现 CLI Cookie 参数时返回错误。
pub fn validate_env_state_conflicts(
    parsed: &WrapperArgs,
    env_state_set: bool,
) -> Result<(), WrapperError> {
    if env_state_set
        && (parsed.no_cookie_sync || parsed.strict_cookie_sync || parsed.has_node_selector())
    {
        return Err(WrapperError::ConflictingFlags(
            "设置 AGENT_BROWSER_STATE 时不能同时使用 --state node:<source-uid>/--profile node:<source-uid>/--no-cookie-sync/--strict-cookie-sync"
                .to_string(),
        ));
    }
    Ok(())
}

fn looks_like_remote_spec(token: &str) -> bool {
    if token.is_empty() || token.starts_with('-') {
        return false;
    }
    if token.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    // 只接受 host:port / [ipv6]:port 形式（HostPort::parse 也接受裸端口，但裸数字已在上面处理）
    token.contains(':') && HostPort::parse(token).is_ok()
}

fn parse_remote(value: &str) -> Result<RemoteSpec, WrapperError> {
    if value.bytes().all(|b| b.is_ascii_digit()) {
        return value
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .map(RemoteSpec::Port)
            .ok_or_else(|| WrapperError::InvalidRemote(value.to_string()));
    }
    match HostPort::parse(value) {
        Ok(hp) if hp.port != 0 && value.contains(':') && !hp.host.is_empty() => {
            Ok(RemoteSpec::HostPort(hp))
        }
        _ => Err(WrapperError::InvalidRemote(value.to_string())),
    }
}

/// 透传参数里（`--` 之前）是否含指定 flag（支持 `--flag value` 与 `--flag=value`）。
#[must_use]
pub fn has_flag(pass: &[String], flag: &str) -> bool {
    let prefix = format!("{flag}=");
    before_double_dash(pass).any(|arg| arg == flag || arg.starts_with(&prefix))
}

fn flag_values<'a>(pass: &'a [String], flag: &str) -> Vec<&'a str> {
    let prefix = format!("{flag}=");
    let mut out = Vec::new();
    let mut iter = before_double_dash(pass).peekable();
    while let Some(arg) = iter.next() {
        if arg == flag {
            if let Some(value) = iter.peek()
                && !value.is_empty()
                && !value.starts_with('-')
            {
                out.push(value.as_str());
            }
        } else if let Some(value) = arg.strip_prefix(&prefix) {
            out.push(value);
        }
    }
    out
}

fn before_double_dash(pass: &[String]) -> impl Iterator<Item = &String> {
    pass.iter().take_while(|arg| arg.as_str() != "--")
}

/// 是否为纯信息命令（`-h` / `--help` / `-V` / `--version`，或 `skills ...` / `session id ...`）。
///
/// 这些命令只读取当前版本的说明或 session id，不需要刷新 state、注入 `--state`
/// 或写 session 注册表。
#[must_use]
pub fn is_info_command(pass: &[String]) -> bool {
    let before: Vec<&String> = before_double_dash(pass).collect();
    let Some(first) = before.first() else {
        return false;
    };
    if matches!(first.as_str(), "-h" | "--help" | "-V" | "--version") {
        return true;
    }
    if before.iter().any(|arg| matches!(arg.as_str(), "-h" | "--help" | "-V" | "--version")) {
        return true;
    }
    if first.as_str() == "skills" {
        return true;
    }
    first.as_str() == "session" && before.get(1).is_some_and(|arg| arg.as_str() == "id")
}

/// 位于命令之前、且会消费下一个参数的 agent-browser 全局选项（用于定位子命令名，
/// 也用于 profile bootstrap 复制全局 launch 配置）。
///
/// 清单按 `agent-browser --help`（0.45.1）的 Authentication / Options 两段核对：
/// 只收录真正会消费取值的**全局**选项；`--timeout` 一类仅属于子命令（`webmcp invoke`、
/// `flow run` 等）的选项不在其中，避免把子命令取值误当全局 launch 配置。
const VALUE_TAKING_GLOBAL_FLAGS: &[&str] = &[
    "--session",
    "--session-name",
    "--namespace",
    "--state",
    "--cdp",
    "--cdp-headers",
    "--profile",
    "--engine",
    "--executable-path",
    "--extension",
    "--init-script",
    "--enable",
    "--args",
    "--user-agent",
    "--proxy",
    "--proxy-bypass",
    "--headers",
    "--color-scheme",
    "--device",
    "--provider",
    "--config",
    "--model",
    "--max-output",
    "--max-sessions",
    "--idle-timeout",
    "--screenshot-dir",
    "--screenshot-format",
    "--screenshot-quality",
    "--input-mode",
    "--download-path",
    "--allowed-domains",
    "--capture",
    "--action-policy",
    "--confirm-actions",
    "--capabilities",
    "--ca-cert",
    "--hide-scrollbars",
    "--smooth-scrolling",
    "--restore-save",
    "--restore-check-url",
    "--restore-check-text",
    "--restore-check-fn",
    "-p",
];

/// 取值为可选的全局选项（`--restore [name]`）：裸写合法，紧跟的非选项 token 视为取值。
const OPTIONAL_VALUE_GLOBAL_FLAGS: &[&str] = &["--restore"];

/// 提取 agent-browser 的子命令名（`--` 之前第一个位置参数，跳过已知带值全局选项）。
#[must_use]
pub fn command_name(pass: &[String]) -> Option<&str> {
    let mut iter = before_double_dash(pass).peekable();
    while let Some(arg) = iter.next() {
        let text = arg.as_str();
        if text.starts_with('-') {
            if !text.contains('=') && VALUE_TAKING_GLOBAL_FLAGS.contains(&text) {
                let _ = iter.next();
            } else if !text.contains('=')
                && OPTIONAL_VALUE_GLOBAL_FLAGS.contains(&text)
                && iter.peek().is_some_and(|value| !value.starts_with('-'))
            {
                // 可选值选项（如 `--restore [name]`）只在紧跟非选项 token 时消费它，
                // 否则会把真正的子命令（如 `close`）误判成取值。
                let _ = iter.next();
            }
            continue;
        }
        return Some(text);
    }
    None
}

/// 是否为 `close` 子命令（用于在成功关闭 session 后清理对应的常驻转发器）。
#[must_use]
pub fn is_close_command(pass: &[String]) -> bool {
    command_name(pass) == Some("close")
}

/// 是否为 `close --all`（清理全部 session 的常驻转发器）。
#[must_use]
pub fn is_close_all_command(pass: &[String]) -> bool {
    if !is_close_command(pass) {
        return false;
    }
    before_double_dash(pass)
        .skip_while(|arg| arg.as_str() != "close")
        .skip(1)
        .any(|arg| arg == "--all")
}

/// 透传参数中（`--` 之前）是否显式出现 `--session` 或 `--session=...`（即使取值缺失或非法）。
///
/// 用于在自动推导作用域 session 前判断用户是否已经尝试指定 session，避免与悬空
/// `--session` 拼出重复标志。
#[must_use]
pub fn has_session_flag(pass: &[String]) -> bool {
    before_double_dash(pass).any(|arg| arg == FLAG_SESSION || arg.starts_with("--session="))
}

/// 解析 session 名：`--session <name>`（或 `--session=<name>`）> `AGENT_BROWSER_SESSION`。
///
/// 都拿不到时返回 `None`（默认 session 名无法确定：只注入不注册）。
#[must_use]
pub fn resolve_session_name(pass: &[String], env_session: Option<&str>) -> Option<String> {
    for value in flag_values(pass, FLAG_SESSION) {
        if !value.is_empty() && value != "--" {
            return Some(value.to_string());
        }
    }
    env_session.filter(|value| !value.is_empty()).map(str::to_string)
}

/// 一次 `abw` 调用的 session 归类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    /// 默认：managed + cookieSync=true，watcher 会注入。
    Managed,
    /// `--no-cookie-sync` / 显式 `--state`：managed + cookieSync=false，watcher 不碰。
    Disabled,
    /// `--remote` / `--cdp` / `--auto-connect`：external，永不注入。
    External,
}

impl LaunchMode {
    /// 对应的注册表 `(kind, cookieSync)`。
    #[must_use]
    pub fn registry_entry(self) -> (SessionKind, bool) {
        match self {
            Self::Managed => (SessionKind::Managed, true),
            Self::Disabled => (SessionKind::Managed, false),
            Self::External => (SessionKind::External, false),
        }
    }
}

impl fmt::Display for LaunchMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Managed => "managed",
            Self::Disabled => "disabled",
            Self::External => "external",
        })
    }
}

/// 拼装最终传给 agent-browser 的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Plan 是启动计划的数据载体，布尔开关彼此独立且由单测覆盖"
)]
pub struct Plan {
    /// 最终传给 agent-browser 的完整 argv。
    pub argv: Vec<String>,
    /// 是否应先刷新 state（默认路径为 true）。
    pub refresh_state: bool,
    /// 是否插入了 `--state <statePath>`。
    pub inject_state: bool,
    /// `--profile node:<uid>` 模式对应的绝对 profile 路径。
    pub profile_path: Option<String>,
    /// 是否需要在执行用户命令前用 state load 预启动 profile session。
    pub bootstrap_profile: bool,
    /// 该 session 的归类。
    pub mode: LaunchMode,
    /// 是否应写注册表（纯信息命令或无法确定 session 名时为 false）。
    pub register: bool,
    /// 是否为纯信息命令（`--help` / `--version` 等）。
    pub info_only: bool,
    /// 解析出的 session 名。
    pub session: Option<String>,
}

/// `build_plan` 的输入（由调用方从环境变量与配置收集）。
#[derive(Debug, Clone)]
pub struct PlanInput<'a> {
    /// 解析后的 abw 参数。
    pub args: &'a WrapperArgs,
    /// `ABX_NO_COOKIE_SYNC` 是否为真值。
    pub env_no_cookie_sync: bool,
    /// `AGENT_BROWSER_STATE` 是否已设置为非空值。
    pub env_state_set: bool,
    /// `AGENT_BROWSER_SESSION` 的值。
    pub env_session: Option<&'a str>,
    /// 由调用方按 `--session-scope` / `ABX_SESSION_SCOPE` 自动推导的 session id（优先级低于显式 `--session` / 环境变量）。
    pub auto_session: Option<&'a str>,
    /// 生效的 storageState 路径（用于 `--state` 或 profile bootstrap）。
    pub state_path: &'a str,
    /// `--profile node:<uid>` 对应的本地托管 profile 路径。
    pub profile_path: Option<&'a str>,
    /// 裸 `--remote` 使用的默认端口（配置 `remote.port` / `ABX_REMOTE_PORT` / 9222）。
    pub remote_port: u16,
}

/// 根据 abw 参数与生效选项拼装最终启动计划。
#[must_use]
pub fn build_plan(input: &PlanInput<'_>) -> Plan {
    let pass = &input.args.pass;
    if is_info_command(pass) {
        return Plan {
            argv: pass.clone(),
            refresh_state: false,
            inject_state: false,
            profile_path: None,
            bootstrap_profile: false,
            mode: LaunchMode::Managed,
            register: false,
            info_only: true,
            session: None,
        };
    }
    let explicit_session = resolve_session_name(pass, input.env_session);
    let auto_session = if explicit_session.is_none() && !has_session_flag(pass) {
        input.auto_session.filter(|session| !session.is_empty())
    } else {
        None
    };
    let session = explicit_session.or_else(|| auto_session.map(str::to_string));
    let register = session.is_some();
    let build =
        |mut argv: Vec<String>, refresh_state: bool, inject_state: bool, mode: LaunchMode| {
            if let Some(auto) = auto_session {
                let starts_with_value_flag =
                    matches!(argv.first().map(String::as_str), Some(FLAG_STATE | FLAG_PROFILE))
                        && argv.len() >= 2;
                let insert_at = if starts_with_value_flag { 2 } else { 0 };
                argv.splice(insert_at..insert_at, [FLAG_SESSION.to_string(), auto.to_string()]);
            }
            Plan {
                argv,
                refresh_state,
                inject_state,
                profile_path: None,
                bootstrap_profile: false,
                mode,
                register,
                info_only: false,
                session: session.clone(),
            }
        };
    // 0) close：控制命令，不注入 state、不刷新 Cookie、不写注册表归类。
    if is_close_command(pass) {
        let mut plan = build(pass.clone(), false, false, LaunchMode::Disabled);
        plan.register = false;
        return plan;
    }
    // 1) --node：由 abw 主入口先建立本地转发并把 --node 解析成 --cdp；这里保底为 external
    if input.args.node.is_some() {
        return build(pass.clone(), false, false, LaunchMode::External);
    }
    // 1) --remote 或显式 --cdp/--auto-connect：external，不注入、不刷新
    if let Some(remote) = &input.args.remote {
        let mut argv = remote.expand(input.remote_port);
        argv.extend(pass.iter().cloned());
        return build(argv, false, false, LaunchMode::External);
    }
    if has_flag(pass, FLAG_CDP) || has_flag(pass, FLAG_AUTO_CONNECT) {
        return build(pass.clone(), false, false, LaunchMode::External);
    }
    // 2) --no-cookie-sync / ABX_NO_COOKIE_SYNC=1：disabled，不注入、不刷新
    if input.args.no_cookie_sync || input.env_no_cookie_sync {
        return build(pass.clone(), false, false, LaunchMode::Disabled);
    }
    // 3) 用户显式 state：不覆盖、不刷新，也不让 watcher 注入
    if input.env_state_set || has_flag(pass, FLAG_STATE) {
        return build(pass.clone(), false, false, LaunchMode::Disabled);
    }
    // 4) 未显式指定 --state node / --profile node：不读取/刷新/注入远端 Cookie
    if !input.args.has_node_selector() {
        return build(pass.clone(), false, false, LaunchMode::Disabled);
    }
    // 5) --state node:<uid>：刷新 state 并在最前面插入 --state <path>
    if input.args.state_node.is_some() {
        let mut argv = Vec::with_capacity(pass.len() + 2);
        argv.push(FLAG_STATE.to_string());
        argv.push(input.state_path.to_string());
        argv.extend(pass.iter().cloned());
        return build(argv, true, true, LaunchMode::Managed);
    }
    // 6) --profile node:<uid>：插入托管 profile 路径，新建 session 前用 state load bootstrap
    if let Some(profile_path) = input.profile_path {
        let mut argv = Vec::with_capacity(pass.len() + 2);
        argv.push(FLAG_PROFILE.to_string());
        argv.push(profile_path.to_string());
        argv.extend(pass.iter().cloned());
        let mut plan = build(argv, true, false, LaunchMode::Managed);
        plan.profile_path = Some(profile_path.to_string());
        plan.bootstrap_profile = true;
        return plan;
    }
    // 不变量：`profile_node` 已选中时 `profile_path` 必然存在——`abw` 只在解析出托管
    // profile 路径后才把该值传入，信息命令与 close 命令在上面的分支已经返回。
    // 走到这里说明调用方违反了该不变量，不做隐式降级以外的事情（保持显式 Disabled）。
    build(pass.clone(), false, false, LaunchMode::Disabled)
}

/// 不消费取值、但会影响 agent-browser 会话/启动配置的全局布尔选项（同上按
/// `agent-browser --help` 0.45.1 的 Options 段核对）。
const BOOLEAN_GLOBAL_FLAGS: &[&str] = &[
    "--headed",
    "--webgpu",
    "--no-webmcp",
    "--no-auto-connect",
    "--ignore-https-errors",
    "--no-ca-cert",
    "--use-system-ca",
    "--allow-file-access",
    "--pin-tab",
    "--no-pin-tab",
    "--content-boundaries",
    "--observe",
    "--confirm-interactive",
    "--no-auto-dialog",
    "--relaunch",
    "--annotate",
    "--json",
    "--debug",
    "--verbose",
    "-v",
    "--quiet",
    "-q",
];

/// 由 profile 模式的实际 argv 构造 `state load` 预启动 argv：
/// 保留命令前后出现的全部全局选项（保证 session/launch 配置与用户命令一致），
/// 把子命令及命令专属参数替换为 `state load <state_path>`。
///
/// agent-browser 允许全局选项出现在子命令之后（如 `open <url> --headed`），
/// 因此这里扫描 `--` 之前的整段参数，只收集已知的全局选项及其取值/布尔开关；
/// 命令专属选项和位置参数不会进入预启动命令。
#[must_use]
pub fn build_profile_bootstrap_argv(argv: &[String], state_path: &str) -> Vec<String> {
    let mut options = Vec::new();
    let mut iter = before_double_dash(argv).peekable();
    while let Some(arg) = iter.next() {
        let text = arg.as_str();
        if !text.starts_with('-') {
            continue;
        }
        if VALUE_TAKING_GLOBAL_FLAGS.contains(&text) {
            // 取值可能以 `-` 开头（如负值），因此无条件吞掉下一个 token；
            // 只有 `--` 之前的内容会被扫描，不会越界到透传段。
            options.push(arg.clone());
            if let Some(value) = iter.next() {
                options.push(value.clone());
            }
            continue;
        }
        if let Some((name, _)) = text.split_once('=')
            && (VALUE_TAKING_GLOBAL_FLAGS.contains(&name)
                || OPTIONAL_VALUE_GLOBAL_FLAGS.contains(&name))
        {
            options.push(arg.clone());
            continue;
        }
        if OPTIONAL_VALUE_GLOBAL_FLAGS.contains(&text) {
            // `--restore [name]`：与 agent-browser 的贪婪解析保持一致，
            // 紧跟的非选项 token 视为 restore key。
            options.push(arg.clone());
            let takes_value = iter.peek().is_some_and(|value| !value.starts_with('-'));
            if takes_value && let Some(value) = iter.next() {
                options.push(value.clone());
            }
            continue;
        }
        if BOOLEAN_GLOBAL_FLAGS.contains(&text) {
            options.push(arg.clone());
        }
    }
    options.push("state".to_string());
    options.push("load".to_string());
    options.push(state_path.to_string());
    options
}

/// 去掉 `build_plan` 在最前面插入的 `--state <path>`（已运行 session 的后续命令不应重复注入）。
#[must_use]
pub fn strip_state_injection(argv: &[String], state_path: &str) -> Vec<String> {
    if argv.first().map(String::as_str) == Some(FLAG_STATE)
        && argv.get(1).map(String::as_str) == Some(state_path)
    {
        argv[2..].to_vec()
    } else {
        argv.to_vec()
    }
}

/// 环境变量的常见真值判断（`1` / `true` / `yes` / `on`，忽略大小写与空白）。
#[must_use]
pub fn is_truthy(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    fn input<'a>(wrapper: &'a WrapperArgs, state_path: &'a str) -> PlanInput<'a> {
        PlanInput {
            args: wrapper,
            env_no_cookie_sync: false,
            env_state_set: false,
            env_session: None,
            auto_session: None,
            state_path,
            profile_path: None,
            remote_port: 9222,
        }
    }

    #[test]
    fn omitted_profile_disables_cookie_injection_and_registers_managed_only_with_session() {
        let parsed =
            parse_args(&args(&["--session", "s1", "open", "https://example.com"])).unwrap();
        let plan = build_plan(&input(&parsed, "/tmp/state.json"));
        assert_eq!(plan.argv, args(&["--session", "s1", "open", "https://example.com"]));
        assert!(!plan.refresh_state);
        assert!(!plan.inject_state);
        assert_eq!(plan.mode, LaunchMode::Disabled);
        assert!(plan.register);
        assert_eq!(plan.session.as_deref(), Some("s1"));
        assert_eq!(LaunchMode::Disabled.registry_entry(), (SessionKind::Managed, false));

        let parsed = parse_args(&args(&["open", "https://example.com"])).unwrap();
        let plan = build_plan(&input(&parsed, "/s.json"));
        assert!(!plan.inject_state);
        assert!(!plan.register);
        assert!(plan.session.is_none());
    }

    #[test]
    fn explicit_state_node_injects_state_first_and_registers_managed() {
        let parsed = parse_args(&args(&[
            "--state",
            "node:mac-2",
            "--session",
            "s1",
            "open",
            "https://example.com",
        ]))
        .unwrap();
        assert_eq!(parsed.state_node.as_deref(), Some("mac-2"));
        assert!(parsed.profile_node.is_none());
        assert_eq!(parsed.pass, args(&["--session", "s1", "open", "https://example.com"]));
        let plan = build_plan(&input(&parsed, "/tmp/state.json"));
        assert_eq!(
            plan.argv,
            args(&["--state", "/tmp/state.json", "--session", "s1", "open", "https://example.com"])
        );
        assert!(plan.refresh_state);
        assert!(plan.inject_state);
        assert!(plan.profile_path.is_none());
        assert!(!plan.bootstrap_profile);
        assert_eq!(plan.mode, LaunchMode::Managed);
        assert!(plan.register);
        assert!(!plan.info_only);
        assert_eq!(plan.session.as_deref(), Some("s1"));
        assert_eq!(LaunchMode::Managed.registry_entry(), (SessionKind::Managed, true));

        let parsed =
            parse_args(&args(&["--state=node:mac-2", "open", "https://example.com"])).unwrap();
        let plan = build_plan(&input(&parsed, "/s.json"));
        assert_eq!(plan.argv, args(&["--state", "/s.json", "open", "https://example.com"]));
        assert!(plan.inject_state);
        assert!(!plan.register);
        assert!(plan.session.is_none());
    }

    #[test]
    fn explicit_profile_node_uses_managed_profile_and_bootstrap() {
        let parsed = parse_args(&args(&[
            "--profile",
            "node:mac-2",
            "--session",
            "s1",
            "open",
            "https://example.com",
        ]))
        .unwrap();
        assert_eq!(parsed.profile_node.as_deref(), Some("mac-2"));
        assert!(parsed.state_node.is_none());
        assert_eq!(parsed.pass, args(&["--session", "s1", "open", "https://example.com"]));
        let mut inp = input(&parsed, "/tmp/state.json");
        inp.profile_path = Some("/data/profiles/node/mac-2");
        let plan = build_plan(&inp);
        assert_eq!(
            plan.argv,
            args(&[
                "--profile",
                "/data/profiles/node/mac-2",
                "--session",
                "s1",
                "open",
                "https://example.com"
            ])
        );
        assert!(plan.refresh_state);
        assert!(!plan.inject_state);
        assert_eq!(plan.profile_path.as_deref(), Some("/data/profiles/node/mac-2"));
        assert!(plan.bootstrap_profile);
        assert_eq!(plan.mode, LaunchMode::Managed);
        assert!(plan.register);
        assert_eq!(plan.session.as_deref(), Some("s1"));

        let parsed =
            parse_args(&args(&["--profile=node:mac-2", "open", "https://example.com"])).unwrap();
        let mut inp = input(&parsed, "/s.json");
        inp.profile_path = Some("/data/profiles/node/mac-2");
        let plan = build_plan(&inp);
        assert_eq!(
            plan.argv,
            args(&["--profile", "/data/profiles/node/mac-2", "open", "https://example.com"])
        );
        assert!(!plan.inject_state);
        assert!(plan.bootstrap_profile);
        assert!(!plan.register);
        assert!(plan.session.is_none());
    }

    #[test]
    fn profile_bootstrap_argv_reuses_global_flags_and_replaces_command() {
        let argv = args(&[
            "--profile",
            "/data/profiles/node/mac-2",
            "--session",
            "s1",
            "--headed",
            "open",
            "https://example.com",
        ]);
        assert_eq!(
            build_profile_bootstrap_argv(&argv, "/tmp/states/mac-2.json"),
            args(&[
                "--profile",
                "/data/profiles/node/mac-2",
                "--session",
                "s1",
                "--headed",
                "state",
                "load",
                "/tmp/states/mac-2.json"
            ])
        );
        let with_equals =
            args(&["--session=s1", "--proxy=http://127.0.0.1:8080", "snapshot", "--json"]);
        assert_eq!(
            build_profile_bootstrap_argv(&with_equals, "/tmp/s.json"),
            args(&[
                "--session=s1",
                "--proxy=http://127.0.0.1:8080",
                "--json",
                "state",
                "load",
                "/tmp/s.json"
            ])
        );

        // 全局选项允许出现在子命令之后：必须同样带入 bootstrap，否则会以不同
        // launch 配置预启动 session。命令专属选项与位置参数不应混入。
        let trailing = args(&[
            "--profile",
            "/p",
            "--session=s1",
            "open",
            "https://x",
            "--headed",
            "--user-agent",
            "UA/1",
            "--full",
            "extra",
        ]);
        assert_eq!(
            build_profile_bootstrap_argv(&trailing, "/state.json"),
            args(&[
                "--profile",
                "/p",
                "--session=s1",
                "--headed",
                "--user-agent",
                "UA/1",
                "state",
                "load",
                "/state.json"
            ])
        );
    }

    #[test]
    fn profile_bootstrap_argv_carries_optional_and_boolean_global_flags() {
        // `--restore [name]` 是可选值全局选项：裸写与带值都必须进入 bootstrap，
        // 否则预启动 session 的 restore key 会与用户命令不一致。
        let with_name = args(&[
            "--profile",
            "/p",
            "--session",
            "s1",
            "--restore",
            "mykey",
            "open",
            "https://x",
        ]);
        assert_eq!(
            build_profile_bootstrap_argv(&with_name, "/s.json"),
            args(&[
                "--profile",
                "/p",
                "--session",
                "s1",
                "--restore",
                "mykey",
                "state",
                "load",
                "/s.json"
            ])
        );

        // 裸写 `--restore` 后面紧跟另一个全局选项时，不得把该选项吞成 restore key。
        let bare = args(&["--profile", "/p", "--restore", "--headed", "open", "https://x"]);
        assert_eq!(
            build_profile_bootstrap_argv(&bare, "/s.json"),
            args(&["--profile", "/p", "--restore", "--headed", "state", "load", "/s.json"])
        );

        // 等号写法的全局布尔/可选值选项同样保留。
        let equals = args(&["--profile", "/p", "--restore=k1", "--annotate", "screenshot"]);
        assert_eq!(
            build_profile_bootstrap_argv(&equals, "/s.json"),
            args(&["--profile", "/p", "--restore=k1", "--annotate", "state", "load", "/s.json"])
        );

        // 子命令私有选项（`--timeout` 仅属 webmcp/flow）不属于全局 launch 配置，不得混入；
        // `--capture` 是全局选项，必须保留并带上取值。
        let command_only = args(&[
            "--profile",
            "/p",
            "open",
            "https://x",
            "--timeout",
            "5000",
            "--capture",
            "flow",
        ]);
        assert_eq!(
            build_profile_bootstrap_argv(&command_only, "/s.json"),
            args(&["--profile", "/p", "--capture", "flow", "state", "load", "/s.json"])
        );
    }

    #[test]
    fn profile_node_with_auto_session_inserts_after_profile_value() {
        let parsed = parse_args(&args(&[
            "--profile",
            "node:mac-2",
            "--session-scope",
            "cwd",
            "open",
            "https://x",
        ]))
        .unwrap();
        let mut inp = input(&parsed, "/s.json");
        inp.profile_path = Some("/p");
        inp.auto_session = Some("abw-cwd-abc123");
        let plan = build_plan(&inp);
        assert_eq!(
            plan.argv,
            args(&["--profile", "/p", "--session", "abw-cwd-abc123", "open", "https://x"])
        );
        assert_eq!(plan.session.as_deref(), Some("abw-cwd-abc123"));
        assert!(plan.bootstrap_profile);

        // bootstrap 同样必须带上自动推导的 session，否则会预启动另一个 session。
        assert_eq!(
            build_profile_bootstrap_argv(&plan.argv, "/s.json"),
            args(&["--profile", "/p", "--session", "abw-cwd-abc123", "state", "load", "/s.json"])
        );
    }

    #[test]
    fn session_scope_auto_session_is_injected_but_explicit_session_wins() {
        let parsed = parse_args(&args(&[
            "--state",
            "node:mac-2",
            "--session-scope",
            "worktree",
            "open",
            "https://x",
        ]))
        .unwrap();
        assert_eq!(parsed.session_scope, Some(SessionScope::Worktree));
        assert_eq!(parsed.pass, args(&["open", "https://x"]));
        let mut inp = input(&parsed, "/s.json");
        inp.auto_session = Some("abw-worktree-abc123");
        let plan = build_plan(&inp);
        assert_eq!(
            plan.argv,
            args(&["--state", "/s.json", "--session", "abw-worktree-abc123", "open", "https://x"])
        );
        assert!(plan.inject_state);
        assert!(plan.refresh_state);
        assert!(plan.register);
        assert_eq!(plan.session.as_deref(), Some("abw-worktree-abc123"));

        let parsed = parse_args(&args(&[
            "--state",
            "node:mac-2",
            "--session-scope=worktree",
            "--session",
            "explicit",
            "open",
        ]))
        .unwrap();
        assert_eq!(parsed.session_scope, Some(SessionScope::Worktree));
        let mut inp = input(&parsed, "/s.json");
        inp.auto_session = Some("abw-worktree-ignored");
        let plan = build_plan(&inp);
        assert_eq!(plan.argv, args(&["--state", "/s.json", "--session", "explicit", "open"]));
        assert_eq!(plan.session.as_deref(), Some("explicit"));

        let parsed =
            parse_args(&args(&["--state", "node:mac-2", "--session-scope", "cwd", "open"]))
                .unwrap();
        assert_eq!(parsed.session_scope, Some(SessionScope::Cwd));
        let mut inp = input(&parsed, "/s.json");
        inp.env_session = Some("from-env");
        inp.auto_session = Some("abw-cwd-ignored");
        let plan = build_plan(&inp);
        assert_eq!(plan.argv, args(&["--state", "/s.json", "open"]));
        assert_eq!(plan.session.as_deref(), Some("from-env"));

        for raw in ["worktree", "WORKTREE", "cwd", "git-root", "off"] {
            let parsed = parse_args(&args(&["--session-scope", raw, "open"])).unwrap();
            assert_eq!(parsed.session_scope, Some(SessionScope::parse(raw).unwrap()), "{raw}");
        }
        assert_eq!(SessionScope::parse("bogus"), None);
        assert_eq!(
            parse_args(&args(&["--session-scope", "bogus", "open"])),
            Err(WrapperError::InvalidSessionScope("bogus".to_string()))
        );
        assert_eq!(
            parse_args(&args(&["--session-scope", "open"])),
            Err(WrapperError::InvalidSessionScope("open".to_string()))
        );
        assert_eq!(parse_args(&args(&["--session-scope"])), Err(WrapperError::MissingSessionScope));
        assert_eq!(
            parse_args(&args(&["--session-scope=", "open"])),
            Err(WrapperError::MissingSessionScope)
        );
        assert_eq!(
            parse_args(&args(&["--session-scope", "--remote", "9222", "open"])),
            Err(WrapperError::MissingSessionScope)
        );

        // 信息命令不注入自动 session
        let parsed =
            parse_args(&args(&["--session-scope", "worktree", "skills", "get", "core"])).unwrap();
        let mut inp = input(&parsed, "/s.json");
        inp.auto_session = Some("abw-worktree-ignored");
        let plan = build_plan(&inp);
        assert!(plan.info_only);
        assert_eq!(plan.argv, args(&["skills", "get", "core"]));
        assert!(plan.session.is_none());
    }

    #[test]
    fn close_command_detection_skips_flag_values() {
        let cases = [
            (args(&["close"]), true, false),
            (args(&["close", "--all"]), true, true),
            (args(&["--session", "s", "close"]), true, false),
            (args(&["--session=close", "open", "https://x"]), false, false),
            (args(&["--session", "close", "snapshot"]), false, false),
            (args(&["--json", "close", "--all"]), true, true),
            (args(&["open", "https://x", "--", "close"]), false, false),
            (args(&["close", "--", "--all"]), true, false),
            (args(&["--namespace", "close", "open", "https://x"]), false, false),
            (args(&["--extension", "close", "open", "https://x"]), false, false),
            (args(&["--init-script", "close", "open", "https://x"]), false, false),
            (args(&["--enable", "close", "open", "https://x"]), false, false),
            (args(&["--screenshot-dir", "close", "open", "https://x"]), false, false),
            (args(&["--input-mode", "close", "open", "https://x"]), false, false),
            // 可选值全局选项 `--restore [name]`：带值时必须跳过取值再找子命令。
            (args(&["--restore", "k1", "close"]), true, false),
            (args(&["--restore=k1", "close"]), true, false),
            (args(&["--restore", "close"]), false, false),
        ];
        for (pass, close, all) in cases {
            assert_eq!(is_close_command(&pass), close, "pass={pass:?}");
            assert_eq!(is_close_all_command(&pass), all, "pass={pass:?}");
        }
    }

    #[test]
    fn close_is_pure_control_command_without_state_or_registry() {
        for raw in [
            vec!["--session", "s", "close"],
            vec!["--session", "s", "--node", "mac", "close"],
            vec!["--session", "s", "--remote", "9222", "close"],
        ] {
            let parsed = parse_args(&args(&raw)).unwrap();
            let plan = build_plan(&input(&parsed, "/s.json"));
            assert_eq!(plan.argv, args(&["--session", "s", "close"]), "raw={raw:?}");
            assert!(!plan.inject_state, "raw={raw:?}");
            assert!(!plan.refresh_state, "raw={raw:?}");
            assert!(!plan.register, "raw={raw:?}");
        }
    }

    #[test]
    fn session_name_precedence_flag_over_env_and_supports_equals() {
        let pass = args(&["--session=flag", "open"]);
        assert_eq!(resolve_session_name(&pass, Some("env")), Some("flag".to_string()));
        let pass2 = args(&["--session", "flag", "open"]);
        assert_eq!(resolve_session_name(&pass2, Some("env")), Some("flag".to_string()));
        let pass3 = args(&["open"]);
        assert_eq!(resolve_session_name(&pass3, Some("env")), Some("env".to_string()));
        assert_eq!(resolve_session_name(&pass3, Some("")), None);
        // `--` 之后的 --session 不算
        let pass4 = args(&["--", "--session", "after"]);
        assert_eq!(resolve_session_name(&pass4, None), None);
        // 悬空或把下一个 flag 当值的 `--session` 不算显式 session
        for pass in [
            args(&["--session", "--", "open"]),
            args(&["--session", "--pin-tab", "open"]),
            args(&["--session"]),
            args(&["--session=", "open"]),
        ] {
            assert_eq!(resolve_session_name(&pass, None), None, "{pass:?}");
            assert!(has_session_flag(&pass), "{pass:?}");
        }
        let pass_after = args(&["--", "--session", "after"]);
        assert!(!has_session_flag(&pass_after));
    }

    #[test]
    fn session_scope_does_not_duplicate_dangling_session_flag() {
        let parsed = parse_args(&args(&[
            "--state",
            "node:mac-2",
            "--session-scope",
            "worktree",
            "--session",
            "--",
            "open",
        ]))
        .unwrap();
        assert_eq!(parsed.pass, args(&["--session", "--", "open"]));
        let mut inp = input(&parsed, "/s.json");
        inp.auto_session = Some("abw-worktree-ignored");
        let plan = build_plan(&inp);
        assert_eq!(plan.argv, args(&["--state", "/s.json", "--session", "--", "open"]));
        assert_eq!(plan.session, None);
        assert!(!plan.register);

        let parsed = parse_args(&args(&[
            "--state",
            "node:mac-2",
            "--session-scope",
            "worktree",
            "--session=",
            "open",
        ]))
        .unwrap();
        let mut inp = input(&parsed, "/s.json");
        inp.auto_session = Some("abw-worktree-ignored");
        let plan = build_plan(&inp);
        assert_eq!(plan.argv, args(&["--state", "/s.json", "--session=", "open"]));
        assert_eq!(plan.session, None);
        assert!(!plan.register);
    }

    #[test]
    fn no_cookie_sync_flag_and_env_disable_injection() {
        let parsed = parse_args(&args(&["--no-cookie-sync", "--session", "s", "open"])).unwrap();
        let plan = build_plan(&input(&parsed, "/s.json"));
        assert_eq!(plan.argv, args(&["--session", "s", "open"]));
        assert!(!plan.refresh_state);
        assert!(!plan.inject_state);
        assert_eq!(plan.mode, LaunchMode::Disabled);
        assert!(plan.register);
        assert_eq!(LaunchMode::Disabled.registry_entry(), (SessionKind::Managed, false));

        let parsed =
            parse_args(&args(&["--profile", "node:mac-2", "--session", "s", "open"])).unwrap();
        let mut inp = input(&parsed, "/s.json");
        inp.env_no_cookie_sync = true;
        let plan = build_plan(&inp);
        assert_eq!(plan.mode, LaunchMode::Disabled);
        assert!(!plan.inject_state);
    }

    #[test]
    fn strict_flag_is_consumed_by_wrapper_and_not_forwarded() {
        let parsed = parse_args(&args(&["--strict-cookie-sync", "open"])).unwrap();
        assert!(parsed.strict_cookie_sync);
        assert_eq!(parsed.pass, args(&["open"]));
    }

    #[test]
    fn explicit_state_is_not_overridden_or_refreshed() {
        let parsed = parse_args(&args(&["--state", "/mine.json", "open"])).unwrap();
        let plan = build_plan(&input(&parsed, "/abx.json"));
        assert_eq!(plan.argv, args(&["--state", "/mine.json", "open"]));
        assert!(!plan.refresh_state);
        assert!(!plan.inject_state);
        assert_eq!(plan.mode, LaunchMode::Disabled);

        let parsed = parse_args(&args(&["--state=/mine.json", "open"])).unwrap();
        let plan = build_plan(&input(&parsed, "/abx.json"));
        assert_eq!(plan.argv, args(&["--state=/mine.json", "open"]));
        assert!(!plan.refresh_state);

        let parsed = parse_args(&args(&["--session", "s", "open"])).unwrap();
        let mut inp = input(&parsed, "/abx.json");
        inp.env_state_set = true;
        let plan = build_plan(&inp);
        assert_eq!(plan.argv, args(&["--session", "s", "open"]));
        assert_eq!(plan.mode, LaunchMode::Disabled);
        assert!(!plan.refresh_state);
    }

    #[test]
    fn cdp_or_auto_connect_marks_external() {
        for raw in [
            vec!["--session", "s", "--cdp", "9222", "open"],
            vec!["--session", "s", "--cdp=http://127.0.0.1:9222", "open"],
            vec!["--session", "s", "--auto-connect", "open"],
        ] {
            let parsed = parse_args(&args(&raw)).unwrap();
            let plan = build_plan(&input(&parsed, "/s.json"));
            assert_eq!(plan.argv, args(&raw));
            assert!(!plan.refresh_state);
            assert!(!plan.inject_state);
            assert_eq!(plan.mode, LaunchMode::External);
            assert!(plan.register);
            assert_eq!(plan.session.as_deref(), Some("s"));
            assert_eq!(LaunchMode::External.registry_entry(), (SessionKind::External, false));
        }
    }

    #[test]
    fn remote_expands_to_cdp_and_pin_tab_without_state() {
        let parsed =
            parse_args(&args(&["--remote", "--session", "s", "open", "https://x"])).unwrap();
        assert_eq!(parsed.remote, Some(RemoteSpec::Default));
        let plan = build_plan(&input(&parsed, "/s.json"));
        assert_eq!(
            plan.argv,
            args(&["--cdp", "9222", "--pin-tab", "--session", "s", "open", "https://x"])
        );
        assert_eq!(plan.mode, LaunchMode::External);
        assert!(!plan.inject_state);
        assert!(!plan.refresh_state);

        let parsed = parse_args(&args(&["--remote", "9333", "open"])).unwrap();
        assert_eq!(parsed.remote, Some(RemoteSpec::Port(9333)));
        assert_eq!(parsed.pass, args(&["open"]));
        let plan = build_plan(&input(&parsed, "/s.json"));
        assert_eq!(plan.argv, args(&["--cdp", "9333", "--pin-tab", "open"]));

        let parsed = parse_args(&args(&["--remote=9444", "open"])).unwrap();
        assert_eq!(parsed.remote, Some(RemoteSpec::Port(9444)));

        let parsed = parse_args(&args(&["--remote", "127.0.0.1:9555", "open"])).unwrap();
        assert_eq!(
            parsed.remote,
            Some(RemoteSpec::HostPort(HostPort { host: "127.0.0.1".into(), port: 9555 }))
        );
        let plan = build_plan(&input(&parsed, "/s.json"));
        assert_eq!(plan.argv, args(&["--cdp", "http://127.0.0.1:9555", "--pin-tab", "open"]));

        let ws_parsed = WrapperArgs {
            remote: Some(RemoteSpec::ChromeWs {
                port: 9666,
                path: "/devtools/browser/test-uuid".to_string(),
            }),
            pass: args(&["open"]),
            ..WrapperArgs::default()
        };
        let plan = build_plan(&input(&ws_parsed, "/s.json"));
        assert_eq!(
            plan.argv,
            args(&["--cdp", "ws://127.0.0.1:9666/devtools/browser/test-uuid", "--pin-tab", "open"])
        );
        assert_eq!(plan.mode, LaunchMode::External);
    }

    #[test]
    fn bare_remote_before_subcommand_does_not_swallow_subcommand() {
        let parsed = parse_args(&args(&["--remote", "open", "https://x"])).unwrap();
        assert_eq!(parsed.remote, Some(RemoteSpec::Default));
        assert_eq!(parsed.pass, args(&["open", "https://x"]));

        // 外部目标与 Cookie 参数冲突直接拒绝
        assert!(parse_args(&args(&["--remote", "--no-cookie-sync", "open"])).is_err());

        // 默认端口来自配置
        let mut inp = input(&parsed, "/s.json");
        inp.remote_port = 9777;
        let plan = build_plan(&inp);
        assert_eq!(plan.argv[0..3], args(&["--cdp", "9777", "--pin-tab"]));
    }

    #[test]
    fn invalid_remote_values_are_rejected() {
        assert!(parse_args(&args(&["--remote", "99999", "open"])).is_err());
        assert!(parse_args(&args(&["--remote=0", "open"])).is_err());
        assert!(parse_args(&args(&["--remote=abc:def", "open"])).is_err());
        // 非法但不是 spec-like 的 token 被当作子命令透传（不会误报错）
        let parsed = parse_args(&args(&["--remote", "abc", "open"])).unwrap();
        assert_eq!(parsed.remote, Some(RemoteSpec::Default));
        assert_eq!(parsed.pass, args(&["abc", "open"]));
    }

    #[test]
    fn double_dash_forces_passthrough() {
        let parsed =
            parse_args(&args(&["--no-cookie-sync", "--", "--no-cookie-sync", "--remote", "x"]))
                .unwrap();
        assert!(parsed.no_cookie_sync);
        assert_eq!(parsed.remote, None);
        assert_eq!(parsed.pass, args(&["--", "--no-cookie-sync", "--remote", "x"]));
        let parsed =
            parse_args(&args(&["--", "--no-cookie-sync", "--remote", "--state", "x"])).unwrap();
        assert!(!parsed.no_cookie_sync);
        assert_eq!(parsed.remote, None);
        assert_eq!(parsed.pass, args(&["--", "--no-cookie-sync", "--remote", "--state", "x"]));
    }

    #[test]
    fn info_commands_are_pure_passthrough() {
        for raw in
            [vec!["--help"], vec!["-h"], vec!["--version"], vec!["-V"], vec!["open", "--help"]]
        {
            let parsed = parse_args(&args(&raw)).unwrap();
            let plan = build_plan(&input(&parsed, "/s.json"));
            assert!(plan.info_only, "{raw:?}");
            assert_eq!(plan.argv, args(&raw));
            assert!(!plan.refresh_state);
            assert!(!plan.inject_state);
            assert!(!plan.register);
            assert!(plan.session.is_none());
        }
        // `--` 之后的 --help 不算信息命令
        let parsed = parse_args(&args(&["echo", "--", "--help"])).unwrap();
        assert!(!is_info_command(&parsed.pass));
    }

    #[test]
    fn skills_and_session_id_are_pure_passthrough() {
        for raw in [
            vec!["skills", "list"],
            vec!["skills", "get", "core"],
            vec!["skills", "get", "core", "--full"],
            vec!["session", "id", "--scope", "worktree"],
        ] {
            let parsed = parse_args(&args(&raw)).unwrap();
            let plan = build_plan(&input(&parsed, "/s.json"));
            assert!(plan.info_only, "{raw:?}");
            assert!(plan.argv == args(&raw), "{raw:?} -> {:?}", plan.argv);
            assert!(!plan.refresh_state, "{raw:?}");
            assert!(!plan.inject_state, "{raw:?}");
            assert!(!plan.register, "{raw:?}");
            assert!(plan.session.is_none(), "{raw:?}");
        }
        // 普通 session 操作仍然走正常路径
        let parsed = parse_args(&args(&["session", "list"])).unwrap();
        assert!(!is_info_command(&parsed.pass));
    }

    #[test]
    fn external_targets_conflict_with_cookie_flags_and_each_other() {
        for raw in [
            vec!["--remote", "--no-cookie-sync", "--session", "s", "open"],
            vec!["--remote", "--strict-cookie-sync", "--session", "s", "open"],
            vec!["--node", "mac-1", "--profile", "node:mac-2", "open"],
            vec!["--cdp", "9222", "--profile", "node:mac-2", "open"],
            vec!["--auto-connect", "--no-cookie-sync", "open"],
            vec!["--remote", "--cdp", "9222", "open"],
            vec!["--remote", "--auto-connect", "open"],
            vec!["--cdp", "9222", "--auto-connect", "open"],
            vec!["--remote", "--pin-tab", "open"],
        ] {
            assert!(parse_args(&args(&raw)).is_err(), "应拒绝 {raw:?}");
        }
        assert!(
            parse_args(&args(&["--state", "/mine.json", "--profile", "node:mac-2", "open"]))
                .is_err()
        );
        assert!(parse_args(&args(&["--state", "/mine.json", "--no-cookie-sync", "open"])).is_err());
        assert!(parse_args(&args(&["--no-cookie-sync", "--strict-cookie-sync", "open"])).is_err());
        assert!(
            parse_args(&args(&["--no-cookie-sync", "--profile", "node:mac-2", "open"])).is_err()
        );
    }

    #[test]
    fn env_state_conflicts_with_cli_cookie_flags() {
        let parsed = parse_args(&args(&["--profile", "node:mac-2", "open"])).unwrap();
        assert!(validate_env_state_conflicts(&parsed, true).is_err());
        let parsed = parse_args(&args(&["open"])).unwrap();
        assert!(validate_env_state_conflicts(&parsed, true).is_ok());
        let parsed = parse_args(&args(&["--profile", "node:mac-2", "open"])).unwrap();
        assert!(validate_env_state_conflicts(&parsed, false).is_ok());
    }

    #[test]
    fn node_flag_parses_and_builds_external_plan() {
        let parsed = parse_args(&args(&["--node", "mac-1", "open", "https://x"])).unwrap();
        assert_eq!(parsed.node, Some(NodeSpec { hub: None, node_id: "mac-1".into(), port: None }));
        assert_eq!(parsed.pass, args(&["open", "https://x"]));
        let plan = build_plan(&input(&parsed, "/s.json"));
        assert_eq!(plan.mode, LaunchMode::External);
        assert!(!plan.inject_state);
        assert!(!plan.refresh_state);

        let parsed = parse_args(&args(&["--node=mac-1:9333", "--session", "s", "open"])).unwrap();
        assert_eq!(
            parsed.node,
            Some(NodeSpec { hub: None, node_id: "mac-1".into(), port: Some(9333) })
        );
        assert_eq!(parsed.pass, args(&["--session", "s", "open"]));
        assert_eq!(NodeSpec::parse("mac-1:9333").unwrap().port_or(9222), 9333);
        assert_eq!(NodeSpec::parse("mac-1").unwrap().port_or(9222), 9222);
        assert!(parse_args(&args(&["--node", "open"])).is_ok());
        assert!(parse_args(&args(&["--node"])).is_err());
        assert!(NodeSpec::parse("mac-1:0").is_err());
        assert!(NodeSpec::parse(":9222").is_err());
        let with_hub = NodeSpec::parse("win11/mac-1:9333").unwrap();
        assert_eq!(
            with_hub,
            NodeSpec { hub: Some("win11".into()), node_id: "mac-1".into(), port: Some(9333) }
        );
        assert!(NodeSpec::parse("bad hub/mac-1").is_err());
        assert!(NodeSpec::parse("win11/").is_err());
        // 畸形取值：非数字端口、多冒号、尾随冒号、选项样式 id/等号写法
        for bad in ["mac-1:abc", "mac-1:9333:9334", "mac-1:", "a b", "-h", "node/x/y", "节点"] {
            assert!(NodeSpec::parse(bad).is_err(), "应拒绝 `{bad}`");
        }
        assert!(parse_args(&args(&["--node=-h", "open"])).is_err());
        assert!(parse_args(&args(&["--node=mac-1:abc", "open"])).is_err());
        assert_eq!(
            NodeSpec::parse("hub-1.local:9222").unwrap(),
            NodeSpec { hub: None, node_id: "hub-1.local".into(), port: Some(9222) }
        );
    }

    #[test]
    fn node_namespace_is_consumed_and_native_options_are_passthrough() {
        let parsed =
            parse_args(&args(&["--profile", "node:mac-2", "--session", "s", "open"])).unwrap();
        assert_eq!(parsed.profile_node.as_deref(), Some("mac-2"));
        assert!(parsed.state_node.is_none());
        assert_eq!(parsed.pass, args(&["--session", "s", "open"]));
        let parsed = parse_args(&args(&["--profile=node:mac-3", "open"])).unwrap();
        assert_eq!(parsed.profile_node.as_deref(), Some("mac-3"));
        assert_eq!(parsed.pass, args(&["open"]));
        let parsed = parse_args(&args(&["--profile", "node:open", "https://x"])).unwrap();
        assert_eq!(parsed.profile_node.as_deref(), Some("open"));
        assert_eq!(parsed.pass, args(&["https://x"]));

        let parsed =
            parse_args(&args(&["--state", "node:mac-2", "--session", "s", "open"])).unwrap();
        assert_eq!(parsed.state_node.as_deref(), Some("mac-2"));
        assert!(parsed.profile_node.is_none());
        assert_eq!(parsed.pass, args(&["--session", "s", "open"]));
        let parsed = parse_args(&args(&["--state=node:mac-3", "open"])).unwrap();
        assert_eq!(parsed.state_node.as_deref(), Some("mac-3"));
        assert_eq!(parsed.pass, args(&["open"]));

        // 原生 agent-browser profile/state 取值原样透传（含等号写法）。
        for raw in [
            vec!["--profile", "Default", "--session", "s", "open"],
            vec!["--profile=Default", "open"],
            vec!["--profile", "/tmp/Chrome Profile", "open"],
            vec!["--state", "/tmp/custom-state.json", "open"],
            vec!["--state=/tmp/custom-state.json", "open"],
        ] {
            let parsed = parse_args(&args(&raw)).unwrap();
            assert!(parsed.profile_node.is_none(), "{raw:?}");
            assert!(parsed.state_node.is_none(), "{raw:?}");
            assert_eq!(parsed.pass, args(&raw), "{raw:?}");
        }
        assert_eq!(
            parse_args(&args(&["open", "--profile=Default"])).unwrap().pass,
            args(&["open", "--profile=Default"])
        );

        for bad in [
            "--profile=node:../evil",
            "--profile=node:default",
            "--profile=node:",
            "--profile=node:@local",
            "--profile=node:@other",
            "--profile=node:-h",
            "--profile=node:a b",
            "--state=node:../evil",
            "--state=node:default",
            "--state=node:",
            "--state=node:@local",
            "--state=node:-h",
            "--state=node:a b",
        ] {
            assert!(parse_args(&args(&[bad, "open"])).is_err(), "应拒绝 {bad}");
        }
        for raw in ["node:../evil", "node:default", "node:", "node:@local", "node:a b"] {
            let err = NodeNamespace::parse_uid(raw).unwrap_err().to_string();
            assert!(err.contains("--state node:<source-uid>"), "{raw}: {err}");
            assert!(err.contains("--profile node:<source-uid>"), "{raw}: {err}");
        }
        assert_eq!(NodeNamespace::parse_uid(" node:mac-2 ").unwrap(), "mac-2");
        // 旧选项明确报错并提示迁移
        for raw in ["--cookie-source", "--cookie-source=mac-2"] {
            assert_eq!(parse_args(&args(&[raw, "open"])), Err(WrapperError::RemovedCookieSource));
        }
        // `--` 之后原样透传，不消费 node: 命名空间
        let parsed = parse_args(&args(&["--", "--profile", "node:mac-2", "open"])).unwrap();
        assert!(parsed.profile_node.is_none());
        assert_eq!(parsed.pass, args(&["--", "--profile", "node:mac-2", "open"]));
        let parsed = parse_args(&args(&["--", "--state", "node:mac-2", "open"])).unwrap();
        assert!(parsed.state_node.is_none());
        assert_eq!(parsed.pass, args(&["--", "--state", "node:mac-2", "open"]));
    }

    #[test]
    fn node_profile_conflicts_with_native_profile_and_flagged_options() {
        for raw in [
            vec!["--profile", "node:mac-2", "--profile", "Default", "open"],
            vec!["--profile=node:mac-2", "--profile=Default", "open"],
            vec!["--profile", "Default", "--profile", "node:mac-2", "open"],
            vec!["--state", "node:mac-2", "--profile", "Default", "open"],
        ] {
            let err = parse_args(&args(&raw)).unwrap_err().to_string();
            assert!(err.contains("不能与原生 --profile"), "{raw:?}: {err}");
        }
        for raw in [
            vec!["--state", "node:mac-2", "--state", "/tmp/state.json", "open"],
            vec!["--profile=node:mac-2", "--state=/tmp/state.json", "open"],
            vec!["--state", "node:mac-2", "--profile", "node:mac-3", "open"],
        ] {
            let err = parse_args(&args(&raw)).unwrap_err().to_string();
            assert!(
                err.contains("不能与显式原生 --state") || err.contains("不能同时使用"),
                "{raw:?}: {err}"
            );
        }
        // `--` 之后的原生 --profile 不作数
        let parsed =
            parse_args(&args(&["--profile", "node:mac-2", "--", "--profile", "Default"])).unwrap();
        assert_eq!(parsed.profile_node.as_deref(), Some("mac-2"));
        assert_eq!(parsed.pass, args(&["--", "--profile", "Default"]));
    }

    #[test]
    fn node_hub_specs_parse_and_query_flags_are_passthrough() {
        let parsed = parse_args(&args(&["--node", "10.66.0.5:7940/n37:9222", "open"])).unwrap();
        let node = parsed.node.unwrap();
        assert_eq!(node.hub.as_deref(), Some("10.66.0.5:7940"));
        assert_eq!(node.node_id, "n37");
        assert_eq!(node.port, Some(9222));
        let parsed = parse_args(&args(&["--node", "win11/leaf", "open"])).unwrap();
        let node = parsed.node.unwrap();
        assert_eq!(node.hub.as_deref(), Some("win11"));
        assert_eq!(node.node_id, "leaf");
        assert_eq!(node.port, None);
        // 查询已改为子命令；根级 --json / --all / --hub / --list-* 不再被 abw 消费
        for raw in [
            vec!["--json", "open"],
            vec!["--all", "open"],
            vec!["--hub", "win11", "open"],
            vec!["--list-nodes"],
            vec!["--list-cookie-sources"],
        ] {
            let parsed = parse_args(&args(&raw)).unwrap();
            assert_eq!(parsed.pass, args(&raw));
        }
    }

    #[test]
    fn truthy_parsing() {
        for v in ["1", "true", "TRUE", " yes ", "On"] {
            assert!(is_truthy(v), "{v}");
        }
        for v in ["", "0", "false", "no"] {
            assert!(!is_truthy(v), "{v}");
        }
    }

    #[test]
    fn strips_injected_state_prefix_only() {
        let argv =
            args(&["--state", "/tmp/state.json", "--session", "s", "open", "https://example.com"]);
        assert_eq!(
            strip_state_injection(&argv, "/tmp/state.json"),
            args(&["--session", "s", "open", "https://example.com"])
        );
        let user = args(&["--state", "/other.json", "open", "x"]);
        assert_eq!(strip_state_injection(&user, "/tmp/state.json"), user);
    }
}
