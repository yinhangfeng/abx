//! `abx` 可执行 crate 的库部分：配置加载、sync 的 IO 层、节点网络与 cookie 同步等。
//!
//! 纯逻辑在 `abx-core`，这里负责文件、网络与进程等副作用，便于二进制入口保持轻薄、
//! 也便于对 IO 行为写单元测试。

pub mod agent_browser;
pub mod cdp;
pub mod chrome_cookie;
pub mod chrome_debug;
pub mod config;
pub mod cookie_pull;
pub mod cookie_sync;
pub mod cookie_watch;
pub mod doctor;
pub mod forwarder;
pub mod init;
pub mod inject;
pub mod lock;
pub mod node_client;
pub mod registry;
pub mod skill;
pub mod status;
pub mod sync;
pub mod system;
pub mod templates;
pub mod tunnel;
pub mod watch;
