//! abx 配置模型：`~/.config/abx/config.toml` 的解析、环境变量覆盖与域过滤规则。

use std::path::PathBuf;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// cookie sink 本地监听端口（只监听回环，由节点网络鉴权后转发访问）。
pub const COOKIE_SINK_PORT: u16 = 9998;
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
/// 默认的 hub 控制端口（`abx node hub add` 省略端口时使用）。
pub const DEFAULT_HUB_PORT: u16 = 7940;
/// 节点说明的最大字符数（按 Unicode 字符计）。
pub const MAX_NODE_DESCRIPTION_CHARS: usize = 200;

/// 校验并规范化节点说明：允许空字符串，禁止换行/控制字符，按 Unicode 字符限制长度。
///
/// # Errors
///
/// 超长或包含控制字符时返回错误文本。
pub fn validate_node_description(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.chars().count() > MAX_NODE_DESCRIPTION_CHARS {
        return Err(format!(
            "节点说明不能超过 {MAX_NODE_DESCRIPTION_CHARS} 个字符（当前 {} 个）",
            value.chars().count()
        ));
    }
    if value.chars().any(char::is_control) {
        return Err("节点说明不能包含换行或其他控制字符".to_string());
    }
    Ok(value.to_string())
}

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
    /// 节点说明无效。
    #[error("节点说明无效: {0}")]
    InvalidNodeDescription(String),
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
    /// 远程 Chrome 调试默认配置。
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

/// `[remote]` 配置节：远程 Chrome 调试默认端口。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteConfig {
    /// Chrome 远程调试端口。
    pub port: u16,
}

impl Default for RemoteConfig {
    fn default() -> Self {
        Self { port: DEFAULT_REMOTE_PORT }
    }
}

/// 节点在 cookie 同步链路中的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CookieSyncMode {
    /// 不参与 cookie 同步。
    #[default]
    Off,
    /// 作为 cookie source：本机 Chrome 的 cookie 经节点网络转发到目标 sink。
    Source,
    /// 作为 cookie sink：本机监听 `127.0.0.1:9998` 接收并写入 sidecar。
    Sink,
}

impl CookieSyncMode {
    /// 解析字符串形式。
    ///
    /// # Errors
    ///
    /// 非 `off` / `source` / `sink` 时返回错误文本。
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "source" => Ok(Self::Source),
            "sink" => Ok(Self::Sink),
            other => Err(format!("无效的 cookie 同步角色 `{other}`（可选：source、sink、off）")),
        }
    }

    /// 稳定的配置字符串。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Source => "source",
            Self::Sink => "sink",
        }
    }
}

/// 目标节点对 Chrome / 远程端口访问的策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChromeAccessMode {
    /// 允许所有已批准节点访问（默认，保持旧行为）。
    #[default]
    All,
    /// 只允许 `[[node.peers]]` 中 `enabled = true` 且 `allow_chrome = true` 的对端访问。
    Allowlist,
}

impl ChromeAccessMode {
    /// 解析字符串形式。
    ///
    /// # Errors
    ///
    /// 非 `all` / `allowlist` 时返回错误文本。
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "allowlist" => Ok(Self::Allowlist),
            other => Err(format!("无效的 Chrome 访问策略 `{other}`（可选：all、allowlist）")),
        }
    }

    /// 稳定的配置字符串。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Allowlist => "allowlist",
        }
    }
}

impl Serialize for ChromeAccessMode {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ChromeAccessMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// 本机在节点网络中的角色（`hub` 同时是完整节点，具备独立客户端身份）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeRole {
    /// hub：监听节点网络并可作为客户端访问其他节点。
    Hub,
    /// 普通 node：通过一个或多个上游 hub 入网。
    Node,
}

impl NodeRole {
    /// 解析字符串形式。
    ///
    /// # Errors
    ///
    /// 非 `hub` / `node` 时返回错误文本。
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "hub" => Ok(Self::Hub),
            "node" => Ok(Self::Node),
            other => Err(format!("无效的节点角色 `{other}`（可选：hub、node）")),
        }
    }

    /// 稳定的配置字符串。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hub => "hub",
            Self::Node => "node",
        }
    }
}

impl Serialize for NodeRole {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for NodeRole {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// `[node]` 配置节：节点身份、监听地址与 hub 加入信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeConfig {
    /// 本机角色（`hub` / `node`）；旧配置缺省时由迁移逻辑按形态推断。
    pub role: Option<NodeRole>,
    /// 本节点 id（`abx node` / `abx hub` 未通过 CLI 指定时使用）。
    pub id: Option<String>,
    /// 本节点说明（展示给 agent / hub 管理员，帮助选择 cookie source；可为空）。
    pub description: String,
    /// 本节点不可变 uid（由密钥派生，与可修改的显示名 `id` 分离）。
    pub uid: Option<String>,
    /// 本节点监听地址（同时用于直连与 node 控制协议）。
    pub listen: String,
    /// 注册给 hub 的直连地址（留空时 hub 使用连接来源 IP + listen 端口）。
    pub advertise: Option<String>,
    /// hub 角色自身使用的网络共享令牌（由 `abx init --as hub` 生成；node 角色使用各 hub 条目自己的 token）。
    pub network_token: String,
    /// 本机节点身份根密钥（`abx init` 自动生成；每个 hub 使用独立派生的申请密钥）。
    pub node_key: Option<String>,
    /// 是否参与 cookie 同步（source / sink / off）。
    pub cookie_sync: CookieSyncMode,
    /// 本机 Chrome / 远程端口访问策略（默认 all）。
    pub chrome_access: ChromeAccessMode,
    /// 连接的多个 hub；node 初始化与连接 hub 解耦，默认初始化为空。
    #[serde(default)]
    pub hubs: Vec<NodeHub>,
    /// 统一的对端配置表：`send_cookie` 是出站 cookie 权限，`allow_chrome` 是入站 Chrome 权限。
    #[serde(default)]
    pub peers: Vec<NodePeer>,
    /// 除 `remote.port` 与 cookie sink 端口外额外允许经节点网络转发的目标端口。
    pub allowed_ports: Vec<u16>,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            role: None,
            id: None,
            description: String::new(),
            uid: None,
            listen: DEFAULT_NODE_LISTEN.to_string(),
            advertise: None,
            network_token: String::new(),
            node_key: None,
            cookie_sync: CookieSyncMode::Off,
            chrome_access: ChromeAccessMode::All,
            hubs: Vec::new(),
            peers: Vec::new(),
            allowed_ports: Vec::new(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_cookie_node_id() -> String {
    "hub".to_string()
}

/// 由节点根密钥派生不可变 uid（与可修改的显示名分离）。
///
/// 旧配置缺少 `uid` 时也会回退到该派生值，因此无需额外迁移即可保持身份连续。
#[must_use]
pub fn node_uid_from_key(node_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"abx-node-uid-v1\0");
    hasher.update(node_key.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(17);
    out.push('u');
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 校验节点 uid 格式（与 node id 使用相同字符集，但更短）。
#[must_use]
pub fn is_valid_node_uid(uid: &str) -> bool {
    let trimmed = uid.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// 一个已配置的上游 hub（只描述连接关系；对端资源授权在 [`NodePeer`] 中独立配置）。
///
/// `uid` 是 hub 的稳定身份（由发现握手获取），`name` 是 hub 当前显示名的本地快照。
/// `key_salt` 仅用于兼容旧配置：旧条目按本地名派生节点密钥，升级后保留原盐值避免重新审批。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeHub {
    /// hub 的不可变稳定 uid（新配置的规范主键）。
    pub uid: String,
    /// hub 当前显示名快照（可随 hub 改名更新）。
    pub name: String,
    /// 旧配置兼容：派生 `node_key` 时使用的固定盐值（为空时使用 `uid` 或旧 `name`）。
    pub key_salt: String,
    /// hub 地址（`host:port`）。
    pub address: String,
    /// 该 hub 审批后独立下发的网络 token。
    pub network_token: String,
}

impl NodeHub {
    /// 规范主键：优先稳定 uid，旧配置回退到本地 name。
    #[must_use]
    pub fn canonical_id(&self) -> &str {
        let uid = self.uid.trim();
        if uid.is_empty() { self.name.trim() } else { uid }
    }

    /// 派生 `node_key` 使用的盐值（旧配置迁移时保留旧本地名）。
    #[must_use]
    pub fn key_salt(&self) -> &str {
        let salt = self.key_salt.trim();
        if salt.is_empty() { self.canonical_id() } else { salt }
    }

    /// 展示给用户的 hub 当前显示名。
    #[must_use]
    pub fn display_name(&self) -> &str {
        let name = self.name.trim();
        if name.is_empty() { self.canonical_id() } else { name }
    }
}

/// 统一的对端配置：同一张表同时管理 cookie 出站授权与 Chrome 入站授权。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodePeer {
    /// 本机内唯一名称（用于 CLI 选择）。
    pub name: String,
    /// 经由哪个已配置 hub 路由到目标节点（也用于匹配该 hub 发来的入站请求）。
    pub hub: String,
    /// 对端节点当前显示名；`"hub"` 表示该 hub 自身。
    #[serde(default = "default_cookie_node_id")]
    pub node_id: String,
    /// 对端节点不可变稳定 uid（为空时兼容旧配置，使用 `node_id` 匹配）。
    #[serde(default)]
    pub node_uid: String,
    /// 是否启用该 peer 条目（同时作用于 `send_cookie` 与 `allow_chrome`）。
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 本节点是否把 cookie 推送给该对端（出站权限，由源节点决定）。
    #[serde(default)]
    pub send_cookie: bool,
    /// 是否允许该对端连接本节点的 Chrome / 远程端口（入站权限，由目标节点决定）。
    #[serde(default)]
    pub allow_chrome: bool,
}

impl Default for NodePeer {
    fn default() -> Self {
        Self {
            name: String::new(),
            hub: String::new(),
            node_id: default_cookie_node_id(),
            node_uid: String::new(),
            enabled: true,
            send_cookie: false,
            allow_chrome: false,
        }
    }
}

impl NodeConfig {
    /// 本节点不可变 uid：优先显式配置，否则由根密钥确定性派生。
    #[must_use]
    pub fn resolved_uid(&self) -> Option<String> {
        if let Some(uid) = self.uid.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            return Some(uid.to_string());
        }
        if let Some(key) = self.node_key.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            return Some(node_uid_from_key(key));
        }
        self.id.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(ToOwned::to_owned)
    }

    /// 按 uid / 显示名 / 地址查找已配置 hub（旧配置名视为 canonical id）。
    #[must_use]
    pub fn hub_by_ref(&self, selector: &str) -> Option<&NodeHub> {
        let selector = selector.trim();
        self.hubs.iter().find(|hub| {
            hub.canonical_id() == selector
                || hub.name.trim() == selector
                || hub.address.trim() == selector
        })
    }

    /// 按 uid 或显示名查找 peer 对应的 hub 配置。
    #[must_use]
    pub fn hub_for_peer(&self, hub_ref: &str) -> Option<&NodeHub> {
        let hub_ref = hub_ref.trim();
        self.hubs.iter().find(|hub| hub.canonical_id() == hub_ref || hub.name.trim() == hub_ref)
    }

    /// 按名称（或 uid）查找 peer。
    #[must_use]
    pub fn peer_by_name(&self, name: &str) -> Option<&NodePeer> {
        let name = name.trim();
        self.peers.iter().find(|peer| peer.name == name)
    }

    /// 查找某个 hub 下的对端节点（目标可用 uid 或旧显示名匹配）。
    #[must_use]
    pub fn peer_by_target(&self, hub: &str, target: &str) -> Option<&NodePeer> {
        self.peers.iter().find(|peer| {
            peer.hub == hub
                && (peer.node_uid == target || (peer.node_uid.is_empty() && peer.node_id == target))
        })
    }

    /// 规范化 peer 的 hub 引用：把可唯一解析的旧 hub 显示名替换成规范 uid，
    /// 并为旧 `node_id = "hub"` 的 peer 补上 hub uid。
    pub fn normalize_peer_links(&mut self) {
        let hubs = &self.hubs;
        for peer in &mut self.peers {
            if let Some(hub) = hubs
                .iter()
                .find(|hub| hub.canonical_id() == peer.hub || hub.name.trim() == peer.hub)
            {
                let canonical = hub.canonical_id().to_string();
                if peer.hub != canonical {
                    peer.hub.clone_from(&canonical);
                }
                if peer.node_id == "hub"
                    && peer.node_uid.trim().is_empty()
                    && !hub.uid.trim().is_empty()
                {
                    peer.node_uid.clone_from(&hub.uid);
                }
            }
        }
    }
}

/// 取 peer 目标节点的稳定身份：优先 `node_uid`；`node_id = "hub"` 回退到该 hub 的 uid。
#[must_use]
pub fn peer_target_identity<'a>(peer: &'a NodePeer, hub_uid: &'a str) -> &'a str {
    let uid = peer.node_uid.trim();
    if !uid.is_empty() {
        return uid;
    }
    if peer.node_id.trim() == "hub" {
        return hub_uid;
    }
    peer.node_id.trim()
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
        let mut value: toml::Value = toml::from_str(toml_str)?;
        let migrated = migrate_legacy_cookie_targets(&mut value);
        let mut config: Self = if migrated {
            let text = toml::to_string(&value).map_err(|err| ConfigError::Toml(err.to_string()))?;
            toml::from_str(&text)?
        } else {
            toml::from_str(toml_str)?
        };
        config.node.normalize_peer_links();
        config.node.description = validate_node_description(&config.node.description)
            .map_err(ConfigError::InvalidNodeDescription)?;
        let _ = config.domain_rules()?;
        Ok(config)
    }

    /// 用环境变量覆盖配置（环境变量优先于配置文件）。
    ///
    /// 支持的变量：`ABX_STATE_PATH`、`ABX_SIDECAR_DB`、`ABX_AGENT_BROWSER`、
    /// `ABX_REMOTE_PORT`、`ABX_WATCH_INTERVAL_MS`、`ABX_NODE_ID`、
    /// `ABX_NODE_LISTEN`、`ABX_NODE_ADVERTISE`。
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
        if let Some(v) = lookup("ABX_REMOTE_PORT") {
            self.remote.port = parse_env_u16("ABX_REMOTE_PORT", &v)?;
        }
        if let Some(v) = lookup("ABX_WATCH_INTERVAL_MS") {
            self.watch.interval_ms = parse_env_u64("ABX_WATCH_INTERVAL_MS", &v)?;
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
        Ok(())
    }

    /// 默认远程 Chrome 调试端口：`remote.port` 为 0 时回退 9222。
    #[must_use]
    pub fn remote_port_or_default(&self) -> u16 {
        if self.remote.port == 0 { 9222 } else { self.remote.port }
    }

    /// 允许经节点网络转发的目标端口：`remote.port`（0 时回退默认 9222）加上 `[node].allowed_ports`。
    #[must_use]
    pub fn allowed_target_ports(&self) -> Vec<u16> {
        let remote_port =
            if self.remote.port == 0 { DEFAULT_REMOTE_PORT } else { self.remote.port };
        let mut ports = vec![remote_port];
        if self.node.cookie_sync == CookieSyncMode::Sink {
            ports.push(COOKIE_SINK_PORT);
        }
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

/// 把旧配置中的 `[[node.cookie_targets]]` 迁移为 `[[node.peers]]`（`send_cookie = true`）。
///
/// 旧 `enabled` 语义保持不变；已被新 `peers` 占用的同名条目保留新条目，不覆盖。
fn migrate_legacy_cookie_targets(value: &mut toml::Value) -> bool {
    let Some(node) = value
        .as_table_mut()
        .and_then(|root| root.get_mut("node"))
        .and_then(toml::Value::as_table_mut)
    else {
        return false;
    };
    let Some(legacy) = node.get("cookie_targets").and_then(toml::Value::as_array) else {
        return false;
    };
    let legacy_items = legacy.clone();
    node.remove("cookie_targets");
    let peers_value =
        node.entry("peers".to_string()).or_insert_with(|| toml::Value::Array(Vec::new()));
    let Some(peers) = peers_value.as_array_mut() else {
        return false;
    };
    let mut names: Vec<String> = Vec::new();
    let mut targets: Vec<(String, String)> = Vec::new();
    for item in peers.iter() {
        let Some(table) = item.as_table() else {
            continue;
        };
        if let Some(name) = table.get("name").and_then(toml::Value::as_str) {
            names.push(name.to_string());
        }
        targets.push((
            table.get("hub").and_then(toml::Value::as_str).unwrap_or_default().to_string(),
            table.get("node_id").and_then(toml::Value::as_str).unwrap_or("hub").to_string(),
        ));
    }
    for item in legacy_items {
        let Some(table) = item.as_table() else {
            continue;
        };
        let Some(name) = table.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        let hub = table.get("hub").and_then(toml::Value::as_str).unwrap_or_default().to_string();
        let node_id =
            table.get("node_id").and_then(toml::Value::as_str).unwrap_or("hub").to_string();
        if names.iter().any(|existing| existing == name)
            || targets.iter().any(|(h, n)| h == &hub && n == &node_id)
        {
            continue;
        }
        let mut peer = toml::map::Map::new();
        peer.insert("name".to_string(), toml::Value::String(name.to_string()));
        peer.insert("hub".to_string(), toml::Value::String(hub.clone()));
        peer.insert("node_id".to_string(), toml::Value::String(node_id.clone()));
        // 旧条目 `enabled` 类型异常时按关闭处理，避免意外开启 cookie 推送。
        let enabled = table.get("enabled").is_none_or(|v| v.as_bool().unwrap_or(false));
        peer.insert("enabled".to_string(), toml::Value::Boolean(enabled));
        peer.insert("send_cookie".to_string(), toml::Value::Boolean(true));
        peer.insert("allow_chrome".to_string(), toml::Value::Boolean(false));
        peers.push(toml::Value::Table(peer));
        names.push(name.to_string());
        targets.push((hub, node_id));
    }
    true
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
        assert_eq!(cfg.remote.port, 9222);
        assert_eq!(cfg.cookie.max, 3000);
        assert_eq!(cfg.node.cookie_sync, CookieSyncMode::Off);
        assert_eq!(cfg.node.hubs.len(), 0);
        assert_eq!(cfg.node.peers.len(), 0);
        assert_eq!(cfg.node.chrome_access, ChromeAccessMode::All);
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

[remote]
port = 9333

[cookie]
max = 100

[node]
cookie_sync = "sink"
chrome_access = "allowlist"
description = "  Mac 工作机：Figma / Slack  "

[[node.hubs]]
name = "win11"
address = "10.0.0.1:7940"
network_token = "tok-1"

[[node.peers]]
name = "n37"
hub = "win11"
node_id = "n37"
enabled = false
send_cookie = true
allow_chrome = true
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
        assert_eq!(cfg.remote.port, 9333);
        assert_eq!(cfg.cookie.max, 100);
        assert_eq!(cfg.node.cookie_sync, CookieSyncMode::Sink);
        assert_eq!(cfg.node.chrome_access, ChromeAccessMode::Allowlist);
        assert_eq!(cfg.node.description, "Mac 工作机：Figma / Slack");
        assert_eq!(cfg.node.hubs.len(), 1);
        let hub = &cfg.node.hubs[0];
        assert_eq!(hub.name, "win11");
        assert_eq!(hub.address, "10.0.0.1:7940");
        assert_eq!(hub.network_token, "tok-1");
        assert_eq!(cfg.node.peers.len(), 1);
        let peer = &cfg.node.peers[0];
        assert_eq!(peer.name, "n37");
        assert_eq!(peer.hub, "win11");
        assert_eq!(peer.node_id, "n37");
        assert!(!peer.enabled);
        assert!(peer.send_cookie);
        assert!(peer.allow_chrome);
    }

    #[test]
    fn migrates_legacy_cookie_targets_to_peers() {
        let toml = r#"
[node]
cookie_sync = "source"

[[node.cookie_targets]]
name = "win11"
hub = "win11"

[[node.cookie_targets]]
name = "lan-a"
hub = "lan"
node_id = "mac-2"
enabled = false
"#;
        let cfg = Config::parse(toml).unwrap();
        assert_eq!(cfg.node.peers.len(), 2);
        assert_eq!(cfg.node.peers[0].name, "win11");
        assert_eq!(cfg.node.peers[0].node_id, "hub");
        assert!(cfg.node.peers[0].enabled);
        assert!(cfg.node.peers[0].send_cookie);
        assert!(!cfg.node.peers[0].allow_chrome);
        assert_eq!(cfg.node.peers[1].name, "lan-a");
        assert_eq!(cfg.node.peers[1].hub, "lan");
        assert_eq!(cfg.node.peers[1].node_id, "mac-2");
        assert!(!cfg.node.peers[1].enabled);
        assert!(cfg.node.peers[1].send_cookie);
        assert!(!cfg.node.peers[1].allow_chrome);
    }

    #[test]
    fn migrates_legacy_cookie_targets_dedupes_targets_and_fails_closed_on_bad_enabled() {
        let toml = r#"
[node]
[[node.peers]]
name = "existing"
hub = "lan"
node_id = "mac-2"
send_cookie = false

[[node.cookie_targets]]
name = "legacy-alias"
hub = "lan"
node_id = "mac-2"

[[node.cookie_targets]]
name = "bad-enabled"
hub = "lab"
node_id = "mac-3"
enabled = "yes"

[[node.cookie_targets]]
hub = "nameless"
"#;
        let cfg = Config::parse(toml).unwrap();
        assert_eq!(cfg.node.peers.len(), 2, "{:?}", cfg.node.peers);
        assert_eq!(cfg.node.peers[0].name, "existing");
        assert!(!cfg.node.peers[0].send_cookie);
        assert_eq!(cfg.node.peers[1].name, "bad-enabled");
        assert!(!cfg.node.peers[1].enabled, "非布尔 enabled 应按关闭处理");
        assert!(cfg.node.peers[1].send_cookie);
    }

    #[test]
    fn chrome_access_parses_trimmed_case_insensitive_values() {
        let cfg = Config::parse("[node]\nchrome_access = \"  AllowList \"\n").unwrap();
        assert_eq!(cfg.node.chrome_access, ChromeAccessMode::Allowlist);
        assert_eq!(serde_json::to_string(&cfg.node.chrome_access).unwrap(), "\"allowlist\"");
        assert!(Config::parse("[node]\nchrome_access = \"bogus\"\n").is_err());
    }

    #[test]
    fn node_description_is_trimmed_and_rejects_control_or_oversize_values() {
        let cfg = Config::parse("[node]\ndescription = \"  Mac mini（Figma）  \"\n").unwrap();
        assert_eq!(cfg.node.description, "Mac mini（Figma）");

        let err = Config::parse("[node]\ndescription = \"line1\\nline2\"\n").unwrap_err();
        assert!(matches!(err, ConfigError::InvalidNodeDescription(_)), "{err}");

        let too_long = "x".repeat(MAX_NODE_DESCRIPTION_CHARS + 1);
        let err = Config::parse(&format!("[node]\ndescription = {too_long:?}\n")).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidNodeDescription(_)), "{err}");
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
        let mut cfg =
            Config::parse("state_path = \"/from/config.json\"\n[remote]\nport = 9223\n").unwrap();
        let env: BTreeMap<String, String> = [
            ("ABX_STATE_PATH", "/from/env.json"),
            ("ABX_SIDECAR_DB", "/tmp/sidecar.db"),
            ("ABX_AGENT_BROWSER", "/opt/agent-browser"),
            ("ABX_REMOTE_PORT", "9444"),
            ("ABX_WATCH_INTERVAL_MS", "1500"),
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
        assert_eq!(cfg.remote.port, 9444);
        assert_eq!(cfg.watch.interval_ms, 1500);
        assert_eq!(cfg.node.hubs.len(), 0);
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
            "[remote]\nport = 9333\n[node]\nid = \"mac-1\"\nlisten = \"0.0.0.0:7940\"\nadvertise = \"10.0.0.2:7940\"\nnetwork_token = \"t\"\ncookie_sync = \"sink\"\nallowed_ports = [9223, 9333, 0]\n[[node.hubs]]\nname = \"win11\"\naddress = \"10.0.0.1:7940\"\nnetwork_token = \"t1\"\n[[node.hubs]]\nname = \"lan\"\naddress = \"10.0.0.3:7940\"\nnetwork_token = \"t2\"\n[[node.peers]]\nname = \"lan-a\"\nhub = \"lan\"\nnode_id = \"mac-2\"\nsend_cookie = true\n[[node.peers]]\nname = \"win11\"\nhub = \"win11\"\nsend_cookie = true\nallow_chrome = true\n",
        )
        .unwrap();
        assert_eq!(cfg.node.id.as_deref(), Some("mac-1"));
        assert_eq!(cfg.node.listen, "0.0.0.0:7940");
        assert_eq!(cfg.node.advertise.as_deref(), Some("10.0.0.2:7940"));
        assert_eq!(cfg.node.network_token, "t");
        assert_eq!(cfg.node.cookie_sync, CookieSyncMode::Sink);
        assert_eq!(cfg.node.hubs.len(), 2);
        assert_eq!(cfg.node.hubs[0].name, "win11");
        assert_eq!(cfg.node.hubs[0].address, "10.0.0.1:7940");
        assert_eq!(cfg.node.hubs[0].network_token, "t1");
        assert_eq!(cfg.node.hubs[1].name, "lan");
        assert_eq!(cfg.node.hubs[1].network_token, "t2");
        assert_eq!(cfg.node.peers.len(), 2);
        assert_eq!(cfg.node.peers[0].name, "lan-a");
        assert_eq!(cfg.node.peers[0].hub, "lan");
        assert_eq!(cfg.node.peers[0].node_id, "mac-2");
        assert!(cfg.node.peers[0].enabled, "enabled 缺省应为 true");
        assert!(cfg.node.peers[0].send_cookie);
        assert!(!cfg.node.peers[0].allow_chrome);
        assert_eq!(cfg.node.peers[1].node_id, "hub", "node_id 缺省应为 hub");
        assert!(cfg.node.peers[1].allow_chrome);
        assert_eq!(cfg.node.allowed_ports, vec![9223, 9333, 0]);
        assert_eq!(cfg.allowed_target_ports(), vec![9223, 9333, 9998]);

        let mut cfg = Config::default();
        let env: BTreeMap<String, String> = [
            ("ABX_NODE_ID", "from-env"),
            ("ABX_NODE_LISTEN", "127.0.0.1:8888"),
            ("ABX_NODE_ADVERTISE", "host:8888"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        cfg.apply_env(|k| env.get(k).cloned()).unwrap();
        assert_eq!(cfg.node.id.as_deref(), Some("from-env"));
        assert_eq!(cfg.node.listen, "127.0.0.1:8888");
        assert_eq!(cfg.node.advertise.as_deref(), Some("host:8888"));
        assert_eq!(cfg.node.hubs.len(), 0);
        // 旧的手工 token 与单 hub 环境变量已被移除
        let mut cfg = Config::default();
        cfg.apply_env(|k| {
            (k == "ABX_NODE_TOKEN" || k == "ABX_NODE_KEY").then(|| "secret".to_string())
        })
        .unwrap();
        assert_eq!(cfg.node.network_token, "");
        assert!(cfg.node.node_key.is_none());
    }
}
