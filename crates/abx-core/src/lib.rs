//! abx 的纯逻辑核心库：cookie/storageState 模型、sidecar 映射、session 注册表与配置。
//!
//! 这里不放任何进程启动、网络或文件系统副作用，便于单测与复用；
//! 具体 IO、CLI 与系统集成放在 `abx` 二进制 crate。

pub mod state;

pub use state::{BrowserState, StateCookie, StateError};
