//! abx 的纯逻辑核心库：cookie/storageState 模型、sidecar 映射、配置、路径、地址解析、
//! session 注册表、CDP 参数映射与 `abw` 参数拼装。
//!
//! 这里不放任何进程启动、网络或文件系统副作用，便于单测与复用；
//! 具体 IO、CLI 与系统集成放在 `abx` 二进制 crate。

pub mod cdp;
pub mod config;
pub mod net;
pub mod node;
pub mod paths;
pub mod registry;
pub mod state;
pub mod wrapper;

pub use cdp::{CdpCookieParam, CdpSameSite, state_cookie_to_cdp_param};
pub use config::{Config, ConfigError, DomainPattern, DomainRules, NodeConfig, NodeRole};
pub use net::{AddrError, HostPort, parse_host_port};
pub use node::{
    ChromeNodeInfo, ErrorCode, GRANT_TTL_SECS, NODE_CAP_COOKIE_REFRESH, NODE_PROTOCOL_VERSION,
    NodeEnvelope, NodeMessage,
};
pub use paths::Paths;
pub use registry::{REGISTRY_VERSION, Registry, RegistryError, SessionEntry, SessionKind};
pub use state::{
    BrowserState, RowSkip, SidecarRow, StateBuildOptions, StateBuildStats, StateCookie, StateError,
};
pub use wrapper::{
    LaunchMode, NodeSpec, Plan, PlanInput, WrapperArgs, WrapperError, build_plan, parse_args,
};
