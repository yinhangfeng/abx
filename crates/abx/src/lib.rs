//! `abx` 可执行 crate 的库部分：配置加载、sync 的 IO 层、relay 转发等。
//!
//! 纯逻辑在 `abx-core`，这里负责文件、网络与进程等副作用，便于二进制入口保持轻薄、
//! 也便于对 IO 行为写单元测试。

pub mod agent_browser;
pub mod agentcookie;
pub mod cdp;
pub mod config;
pub mod doctor;
pub mod init;
pub mod inject;
pub mod registry;
pub mod relay;
pub mod remote;
pub mod skill;
pub mod status;
pub mod sync;
pub mod system;
pub mod templates;
pub mod tunnel;
pub mod watch;
