//! abx 的纯逻辑核心库：cookie/storageState 模型、sidecar 映射、配置、路径与地址解析。
//!
//! 这里不放任何进程启动、网络或文件系统副作用，便于单测与复用；
//! 具体 IO、CLI 与系统集成放在 `abx` 二进制 crate。

pub mod config;
pub mod net;
pub mod paths;
pub mod state;

pub use config::{Config, ConfigError, DomainPattern, DomainRules};
pub use net::{AddrError, HostPort, parse_host_port};
pub use paths::Paths;
pub use state::{
    BrowserState, RowSkip, SidecarRow, StateBuildOptions, StateBuildStats, StateCookie, StateError,
};
