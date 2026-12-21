//! abx 配置模型：`~/.config/abx/config.toml` 的解析、环境变量覆盖与域过滤规则。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 默认的 relay 监听地址。
pub const DEFAULT_RELAY_LISTEN: &str = "127.0.0.1:9999";
/// 默认的 relay 目标地址。
pub const DEFAULT_RELAY_TARGET: &str = "127.0.0.1:9998";
/// 默认的 watch 轮询间隔（毫秒）。
pub const DEFAULT_WATCH_INTERVAL_MS: u64 = 5000;
/// 默认的 remote 隧道端口（Chrome 调试端口）。
pub const DEFAULT_REMOTE_PORT: u16 = 9222;
/// 默认保留的最多 cookie 条数。
pub const DEFAULT_COOKIE_MAX: usize = 3000;
/// 默认的 node 监听地址（仅回环；跨机直连需显式配置 `--listen 0.0.0.0:7940` 或等价配置）。
pub const DEFAULT_NODE_LISTEN: &str = "127.0.0.1:7940";
/// 默认的 hub 监听地址（所有网卡；其他节点需要能连到 hub）。
pub const DEFAULT_HUB_LISTEN: &str = "0.0.0.0:7940";

/// 配置相关错误。
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// `TOML` 语法或字段类型错误。
    #[error("配置文件解析失败: {0}")]
    Toml(String),
    /// 域过滤规则无效。
    #[error("无效的域过滤规则 `{pattern}`: {reason}")]
    InvalidDomainPattern {
        /// 原始规则文本。
        pattern: String,
        /// 失败原因。
        reason: String,
    },
    /// 环境变量取值无效。
    #[error("环境变量 `{name}` 的值 `{value}` 无效: {reason}")]
    InvalidEnv {
        /// 环境变量名。
        name: String,
        /// 原始值。
        value: String,
        /// 失败原因。
        reason: String,
    },
}

impl From<toml::de::Error> for ConfigError {
    fn from(err: toml::de::Error) -> Self {
        Self::Toml(err.to_string())
    }
}

/// 顶层配置（对应 `config.toml`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    /// 覆盖 agent-browser 可执行文件路径。
    pub agent_browser_path: Option<PathBuf>,
    /// 覆盖生成的 storageState 路径（默认 `~/.cache/abx/state.json`）。
    pub state_path: Option<PathBuf>,
    /// 覆盖 agentcookie sidecar 数据库路径（默认 `~/.agentcookie/cookies-plain.db`）。
    pub sidecar_db: Option<PathBuf>,
    /// watcher 配置。
    pub watch: WatchConfig,
    /// relay 配置。
    pub relay: RelayConfig,
    /// remote 隧道配置。
    pub remote: RemoteConfig,
    /// 节点网络配置（hub / node / connect）。
    pub node: NodeConfig,
    /// 域白名单（为空表示不过滤）。
    pub domain_allowlist: Vec<String>,
    /// 域黑名单（优先于白名单）。
    pub domain_blocklist: Vec<String>,
    /// cookie 输出配置。
    pub cookie: CookieConfig,
}

/// `[watch]` 配置节。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchConfig {
    /// 轮询间隔（毫秒）。
    pub interval_ms: u64,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self { interval_ms: DEFAULT_WATCH_INTERVAL_MS }
    }
}

/// `[relay]` 配置节。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayConfig {
    /// 监听地址。
    pub listen: String,
    /// 目标地址。
    pub target: String,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self { listen: DEFAULT_RELAY_LISTEN.to_string(), target: DEFAULT_RELAY_TARGET.to_string() }
    }
}

/// `[remote]` 配置节。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteConfig {
    /// 默认 SSH 主机。
    pub host: Option<String>,
    /// 默认隧道端口。
    pub port: u16,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self { host: None, port: DEFAULT_REMOTE_PORT }
    }
}

/// `[node]` 配置节：节点身份、监听地址与 hub 加入信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeConfig {
    /// 本节点 id（`abx node` / `abx hub` 未通过 CLI 指定时使用）。
    pub id: Option<String>,
    /// 本节点监听地址（同时用于直连与 node 控制协议）。
    pub listen: String,
    /// 注册给 hub 的直连地址（留空时 hub 使用连接来源 IP + listen 端口）。
    pub advertise: Option<String>,
    /// 上游 hub 地址（`abx node` 使用；`abx hub` 忽略）。
    pub hub: Option<String>,
    /// 节点网络共享令牌（由 hub 审批后自动下发；手工模式也可显式配置）。
    pub token: String,
    /// 本机节点私钥（首次 `abx init --as node` 自动生成，用于向 hub 申请加入与身份校验）。
    pub node_key: Option<String>,
    /// 除 `remote.port` 外额外允许经节点网络转发的目标端口（默认仅允许 `remote.port`）。
    pub allowed_ports: Vec<u16>,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            id: None,
            listen: DEFAULT_NODE_LISTEN.to_string(),
            advertise: None,
            hub: None,
            token: String::new(),
            node_key: None,
            allowed_ports: Vec::new(),
        }
    }
}

/// `[cookie]` 配置节。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CookieConfig {
    /// 生成 state 时最多保留的 cookie 条数。
    pub max: usize,
}

impl Default for CookieConfig {
    fn default() -> Self {
        Self { max: DEFAULT_COOKIE_MAX }
    }
}

impl Config {
    /// 解析 `TOML` 文本，并提前校验域过滤规则。
    ///
    /// # Errors
    ///
    /// `TOML` 语法错误、字段类型错误或域过滤规则非法时返回 [`ConfigError`]。
    pub fn parse(toml_str: &str) -> Result<Self, ConfigError> {
        let config: Self = toml::from_str(toml_str)?;
        let _ = config.domain_rules()?;
        Ok(config)
    }

    /// 用环境变量覆盖配置（环境变量优先于配置文件）。
    ///
    /// 支持的变量：`ABX_STATE_PATH`、`ABX_SIDECAR_DB`、`ABX_AGENT_BROWSER`、
    /// `ABX_REMOTE_HOST`、`ABX_REMOTE_PORT`、`ABX_WATCH_INTERVAL_MS`、
    /// `ABX_RELAY_LISTEN`、`ABX_RELAY_TARGET`、`ABX_NODE_ID`、`ABX_NODE_LISTEN`、
    /// `ABX_NODE_ADVERTISE`、`ABX_NODE_HUB`、`ABX_NODE_TOKEN`。
    ///
    /// # Errors
    ///
    /// 数值型环境变量无法解析时返回 [`ConfigError::InvalidEnv`]。
    pub fn apply_env<F>(&mut self, get: F) -> Result<(), ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let lookup = |name: &str| get(name).filter(|v| !v.is_empty());
        if let Some(v) = lookup("ABX_STATE_PATH") {
            self.state_path = Some(PathBuf::from(v));
        }
        if let Some(v) = lookup("ABX_SIDECAR_DB") {
            self.sidecar_db = Some(PathBuf::from(v));
        }
        if let Some(v) = lookup("ABX_AGENT_BROWSER") {
            self.agent_browser_path = Some(PathBuf::from(v));
        }
        if let Some(v) = lookup("ABX_REMOTE_HOST") {
            self.remote.host = Some(v);
        }
        if let Some(v) = lookup("ABX_REMOTE_PORT") {
            self.remote.port = parse_env_u16("ABX_REMOTE_PORT", &v)?;
        }
        if let Some(v) = lookup("ABX_WATCH_INTERVAL_MS") {
            self.watch.interval_ms = parse_env_u64("ABX_WATCH_INTERVAL_MS", &v)?;
        }
        if let Some(v) = lookup("ABX_RELAY_LISTEN") {
            self.relay.listen = v;
        }
        if let Some(v) = lookup("ABX_RELAY_TARGET") {
            self.relay.target = v;
        }
        if let Some(v) = lookup("ABX_NODE_ID") {
            self.node.id = Some(v);
        }
        if let Some(v) = lookup("ABX_NODE_LISTEN") {
            self.node.listen = v;
        }
        if let Some(v) = lookup("ABX_NODE_ADVERTISE") {
            self.node.advertise = Some(v);
        }
        if let Some(v) = lookup("ABX_NODE_HUB") {
            self.node.hub = Some(v);
        }
        if let Some(v) = lookup("ABX_NODE_TOKEN") {
            self.node.token = v;
        }
        if let Some(v) = lookup("ABX_NODE_KEY") {
            self.node.node_key = Some(v);
        }
        Ok(())
    }

    /// 允许经节点网络转发的目标端口：`remote.port`（0 时回退默认 9222）加上 `[node].allowed_ports`。
    #[must_use]
    pub fn allowed_target_ports(&self) -> Vec<u16> {
        let remote_port =
            if self.remote.port == 0 { DEFAULT_REMOTE_PORT } else { self.remote.port };
        let mut ports = vec![remote_port];
        ports.extend(self.node.allowed_ports.iter().copied().filter(|port| *port != 0));
        ports.sort_unstable();
        ports.dedup();
        ports
    }

    /// 由配置中的 allowlist / blocklist 构造并校验域过滤规则。
    ///
    /// # Errors
    ///
    /// 任意一条规则非法时返回 [`ConfigError::InvalidDomainPattern`]。
    pub fn domain_rules(&self) -> Result<DomainRules, ConfigError> {
        DomainRules::new(&self.domain_allowlist, &self.domain_blocklist)
    }
}

fn parse_env_u16(name: &str, value: &str) -> Result<u16, ConfigError> {
    value.parse::<u16>().map_err(|e| ConfigError::InvalidEnv {
        name: name.to_string(),
        value: value.to_string(),
        reason: e.to_string(),
    })
}

fn parse_env_u64(name: &str, value: &str) -> Result<u64, ConfigError> {
    value.parse::<u64>().map_err(|e| ConfigError::InvalidEnv {
        name: name.to_string(),
        value: value.to_string(),
        reason: e.to_string(),
    })
}

/// 单条域过滤规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainPattern {
    /// 精确 host：`example.com` 只匹配 `example.com`。
    Exact(String),
    /// 含子域：`.example.com` 或通配 `%.example.com` 匹配 `example.com` 及其所有子域。
    WithSubdomains(String),
}

impl DomainPattern {
    /// 解析一条规则文本。
    ///
    /// 支持三种写法：精确 host（`example.com`）、前导点后缀（`.example.com`）、
    /// 通配后缀（`%.example.com`）。
    ///
    /// # Errors
    ///
    /// 规则为空或包含不支持的字符时返回 [`ConfigError::InvalidDomainPattern`]。
    pub fn parse(raw: &str) -> Result<Self, ConfigError> {
        let trimmed = raw.trim().trim_end_matches('.').to_ascii_lowercase();
        if trimmed.is_empty() {
            return Err(invalid_pattern(raw, "规则不能为空"));
        }
        let (with_subdomains, base) = if let Some(rest) = trimmed.strip_prefix("%.") {
            (true, rest)
        } else if let Some(rest) = trimmed.strip_prefix('.') {
            (true, rest)
        } else {
            (false, trimmed.as_str())
        };
        if base.is_empty() {
            return Err(invalid_pattern(raw, "缺少主机名"));
        }
        if base.chars().any(|c| c.is_whitespace() || matches!(c, '*' | '%' | '/' | '@' | ':')) {
            return Err(invalid_pattern(
                raw,
                "只支持精确 host、前导点后缀 `.example.com` 或通配 `%.example.com`",
            ));
        }
        Ok(if with_subdomains {
            Self::WithSubdomains(base.to_string())
        } else {
            Self::Exact(base.to_string())
        })
    }

    /// 判断该规则是否命中给定的 host（忽略前导点与大小写）。
    #[must_use]
    pub fn matches(&self, host: &str) -> bool {
        let h = host.trim().trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
        if h.is_empty() {
            return false;
        }
        match self {
            Self::Exact(domain) => h == *domain,
            Self::WithSubdomains(domain) => h == *domain || h.ends_with(&format!(".{domain}")),
        }
    }
}

fn invalid_pattern(pattern: &str, reason: &str) -> ConfigError {
    ConfigError::InvalidDomainPattern { pattern: pattern.to_string(), reason: reason.to_string() }
}

/// 域过滤规则集合：黑名单优先剔除，白名单非空时只保留命中项。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DomainRules {
    allow: Vec<DomainPattern>,
    block: Vec<DomainPattern>,
}

impl DomainRules {
    /// 从原始规则列表构造并校验。
    ///
    /// # Errors
    ///
    /// 任意一条规则非法时返回 [`ConfigError::InvalidDomainPattern`]。
    pub fn new(allow: &[String], block: &[String]) -> Result<Self, ConfigError> {
        Ok(Self { allow: parse_patterns(allow)?, block: parse_patterns(block)? })
    }

    /// 判断某个 host（sidecar 的 `host_key`，可带前导点）是否允许输出。
    #[must_use]
    pub fn allows(&self, host: &str) -> bool {
        if self.block.iter().any(|p| p.matches(host)) {
            return false;
        }
        self.allow.is_empty() || self.allow.iter().any(|p| p.matches(host))
    }
}

fn parse_patterns(raw: &[String]) -> Result<Vec<DomainPattern>, ConfigError> {
    raw.iter().map(|p| DomainPattern::parse(p)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn empty_toml_yields_defaults() {
        let cfg = Config::parse("").unwrap();
        assert_eq!(cfg, Config::default());
        assert_eq!(cfg.watch.interval_ms, 5000);
        assert_eq!(cfg.relay.listen, DEFAULT_RELAY_LISTEN);
        assert_eq!(cfg.relay.target, DEFAULT_RELAY_TARGET);
        assert_eq!(cfg.remote.port, 9222);
        assert_eq!(cfg.remote.host, None);
        assert_eq!(cfg.cookie.max, 3000);
        assert_eq!(cfg.domain_allowlist.len(), 0);
        assert_eq!(cfg.domain_blocklist.len(), 0);
        assert!(cfg.domain_rules().unwrap().allows("example.com"));
    }

    #[test]
    fn parses_documented_fields() {
        let toml = r#"
agent_browser_path = "/usr/local/bin/agent-browser"
state_path = "/tmp/state.json"
sidecar_db = "/tmp/cookies.db"
domain_allowlist = ["example.com", ".foo.org", "%.bar.io"]
domain_blocklist = ["ads.example.com"]

[watch]
interval_ms = 1000

[relay]
listen = "10.37.52.33:9999"
target = "127.0.0.1:9999"

[remote]
host = "n37"
port = 9333

[cookie]
max = 100
"#;
        let cfg = Config::parse(toml).unwrap();
        assert_eq!(
            cfg.agent_browser_path.as_deref(),
            Some(std::path::Path::new("/usr/local/bin/agent-browser"))
        );
        assert_eq!(cfg.state_path.as_deref(), Some(std::path::Path::new("/tmp/state.json")));
        assert_eq!(cfg.sidecar_db.as_deref(), Some(std::path::Path::new("/tmp/cookies.db")));
        assert_eq!(cfg.domain_allowlist.len(), 3);
        assert_eq!(cfg.domain_blocklist, vec!["ads.example.com".to_string()]);
        assert_eq!(cfg.watch.interval_ms, 1000);
        assert_eq!(cfg.relay.listen, "10.37.52.33:9999");
        assert_eq!(cfg.remote.host.as_deref(), Some("n37"));
        assert_eq!(cfg.remote.port, 9333);
        assert_eq!(cfg.cookie.max, 100);
    }

    #[test]
    fn invalid_toml_reports_error_with_position() {
        let err = Config::parse("[watch]\ninterval_ms = \"oops\"\n").unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, ConfigError::Toml(_)));
        assert!(msg.contains("解析失败"), "{msg}");
        assert!(msg.contains("line 2") || msg.contains("第 2 行"), "{msg}");
    }

    #[test]
    fn env_overrides_config_and_defaults() {
        let mut cfg = Config::parse(
            "state_path = \"/from/config.json\"\n[relay]\nlisten = \"127.0.0.1:1111\"\n",
        )
        .unwrap();
        let env: BTreeMap<String, String> = [
            ("ABX_STATE_PATH", "/from/env.json"),
            ("ABX_SIDECAR_DB", "/tmp/sidecar.db"),
            ("ABX_AGENT_BROWSER", "/opt/agent-browser"),
            ("ABX_REMOTE_HOST", "n37"),
            ("ABX_REMOTE_PORT", "9444"),
            ("ABX_WATCH_INTERVAL_MS", "1500"),
            ("ABX_RELAY_LISTEN", "10.0.0.1:9999"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        cfg.apply_env(|k| env.get(k).cloned()).unwrap();
        assert_eq!(cfg.state_path.as_deref(), Some(std::path::Path::new("/from/env.json")));
        assert_eq!(cfg.sidecar_db.as_deref(), Some(std::path::Path::new("/tmp/sidecar.db")));
        assert_eq!(
            cfg.agent_browser_path.as_deref(),
            Some(std::path::Path::new("/opt/agent-browser"))
        );
        assert_eq!(cfg.remote.host.as_deref(), Some("n37"));
        assert_eq!(cfg.remote.port, 9444);
        assert_eq!(cfg.watch.interval_ms, 1500);
        assert_eq!(cfg.relay.listen, "10.0.0.1:9999");
        // 未被环境变量覆盖的字段保持配置文件里的值
        assert_eq!(cfg.relay.target, DEFAULT_RELAY_TARGET);
    }

    #[test]
    fn env_rejects_invalid_numbers() {
        let mut cfg = Config::default();
        let err =
            cfg.apply_env(|k| (k == "ABX_REMOTE_PORT").then(|| "abc".to_string())).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidEnv { .. }));
    }

    #[test]
    fn env_empty_string_is_ignored() {
        let mut cfg = Config::default();
        cfg.apply_env(|k| (k == "ABX_STATE_PATH").then(String::new)).unwrap();
        assert_eq!(cfg.state_path, None);
    }

    #[test]
    fn exact_pattern_matches_only_exact_host() {
        let rules = DomainRules::new(&["example.com".into()], &[]).unwrap();
        assert!(rules.allows("example.com"));
        assert!(rules.allows(".example.com"));
        assert!(rules.allows("EXAMPLE.com"));
        assert!(!rules.allows("www.example.com"));
        assert!(!rules.allows("evil-example.com"));
    }

    #[test]
    fn dot_prefix_matches_subdomains_without_false_positives() {
        let rules = DomainRules::new(&[".example.com".into()], &[]).unwrap();
        assert!(rules.allows("example.com"));
        assert!(rules.allows("www.example.com"));
        assert!(rules.allows("a.b.example.com"));
        assert!(rules.allows(".example.com"));
        assert!(!rules.allows("evil-example.com"));
        assert!(!rules.allows("example.com.evil.net"));
    }

    #[test]
    fn wildcard_matches_subdomains() {
        let rules = DomainRules::new(&["%.example.com".into()], &[]).unwrap();
        assert!(rules.allows("example.com"));
        assert!(rules.allows("api.example.com"));
        assert!(!rules.allows("evil-example.com"));
    }

    #[test]
    fn blocklist_takes_precedence_over_allowlist() {
        let rules =
            DomainRules::new(&[".example.com".into()], &["ads.example.com".into()]).unwrap();
        assert!(rules.allows("www.example.com"));
        assert!(!rules.allows("ads.example.com"));
        assert!(rules.allows("sub.ads.example.com")); // 精确规则只挡 ads.example.com
    }

    #[test]
    fn empty_allowlist_allows_everything_except_blocked() {
        let rules = DomainRules::new(&[], &[".tracker.io".into()]).unwrap();
        assert!(rules.allows("example.com"));
        assert!(rules.allows("anything.dev"));
        assert!(!rules.allows("tracker.io"));
        assert!(!rules.allows("x.tracker.io"));
    }

    #[test]
    fn rejects_invalid_patterns() {
        for bad in ["", "  ", ".", "%.", "a b.com", "**.example.com", "exa*mple.com"] {
            assert!(
                matches!(DomainPattern::parse(bad), Err(ConfigError::InvalidDomainPattern { .. })),
                "应当拒绝 `{bad}`"
            );
        }
        assert!(matches!(
            Config::parse("domain_allowlist = [\"\"]"),
            Err(ConfigError::InvalidDomainPattern { .. })
        ));
    }

    #[test]
    fn parses_node_config_and_env_overrides() {
        let default_node = Config::default();
        assert_eq!(default_node.node.listen, "127.0.0.1:7940");
        assert!(!default_node.node.listen.starts_with("0.0.0.0"), "默认仅监听回环");
        assert_eq!(default_node.node.allowed_ports, Vec::<u16>::new());
        assert_eq!(default_node.allowed_target_ports(), vec![9222]);

        let cfg = Config::parse(
            "[remote]\nport = 9333\n[node]\nid = \"mac-1\"\nlisten = \"0.0.0.0:7940\"\nadvertise = \"10.0.0.2:7940\"\nhub = \"10.0.0.1:7940\"\ntoken = \"t\"\nallowed_ports = [9223, 9333, 0]\n",
        )
        .unwrap();
        assert_eq!(cfg.node.id.as_deref(), Some("mac-1"));
        assert_eq!(cfg.node.listen, "0.0.0.0:7940");
        assert_eq!(cfg.node.advertise.as_deref(), Some("10.0.0.2:7940"));
        assert_eq!(cfg.node.hub.as_deref(), Some("10.0.0.1:7940"));
        assert_eq!(cfg.node.token, "t");
        assert_eq!(cfg.node.allowed_ports, vec![9223, 9333, 0]);
        assert_eq!(cfg.allowed_target_ports(), vec![9223, 9333]);

        let mut cfg = Config::default();
        let env: BTreeMap<String, String> = [
            ("ABX_NODE_ID", "from-env"),
            ("ABX_NODE_LISTEN", "127.0.0.1:8888"),
            ("ABX_NODE_ADVERTISE", "host:8888"),
            ("ABX_NODE_HUB", "hub:7940"),
            ("ABX_NODE_TOKEN", "secret"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        cfg.apply_env(|k| env.get(k).cloned()).unwrap();
        assert_eq!(cfg.node.id.as_deref(), Some("from-env"));
        assert_eq!(cfg.node.listen, "127.0.0.1:8888");
        assert_eq!(cfg.node.advertise.as_deref(), Some("host:8888"));
        assert_eq!(cfg.node.hub.as_deref(), Some("hub:7940"));
        assert_eq!(cfg.node.token, "secret");
    }
}
