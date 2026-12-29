# 架构决策记录（ADR）

记录对 abx 结构、依赖、分发或契约有长期影响的决策。格式见 `0000-template.md`。

| 编号 | 标题 | 状态 |
| --- | --- | --- |
| [0001](0001-workspace-and-distribution.md) | Rust workspace 结构、工具链 harness 与 npm 优先分发 | 已接受 |
| [0002](0002-m1-config-sync-relay.md) | M1：配置模型、sidecar 读取与 storageState 生成、`abx relay` | 已接受 |
| [0003](0003-m2-cdp-inject-watch.md) | M2：CDP 注入、session 注册表、`abx inject` 与 `abx watch` | 已接受 |
| [0004](0004-m3-abw-wrapper.md) | M3：`abw` wrapper 参数解析与 session 注册 | 已接受 |
| [0005](0005-m4-init-agentcookie.md) | M4：`abx init` / `abx uninstall`、托管 agentcookie 与 `abx agentcookie` 透传 | 已接受（托管下载/透传部分由 0029 取代） |
| [0006](0006-m5-remote-skill-doctor-status.md) | M5：`abx remote` 隧道、skill CLI、`abx doctor` 与 `abx status` | 已接受 |
| [0007](0007-m6-docs-packaging.md) | M6：文档定稿、已实现契约、npm 打包验证与端到端清单 | 已接受 |
| [0008](0008-v0.2-node-network-hardening.md) | v0.2 节点网络安全与可靠性加固 | 已接受 |
| [0009](0009-npm-trusted-publisher.md) | npm Trusted Publisher 与首次占位发布 | 已接受 |
| [0010](0010-crates-io-distribution.md) | 增加 crates.io 发布渠道 | 已接受 |
| [0011](0011-node-key-enrollment.md) | 节点本地密钥自动注册与 hub 审批 | 已接受 |
| [0012](0012-unified-node-network-cookie-remote.md) | 节点网络统一承载 cookie 同步与远程 Chrome，移除旧兼容路径 | 已接受 |
| [0013](0013-derive-agentcookie-shared-secret.md) | 由节点网络 token 自动派生 agentcookie shared_secret | 已接受 |
| [0014](0014-embedded-abx-skill.md) | 分离 abx 自身 skill 与 abw 改版 agent-browser skill | 已接受 |
| [0015](0015-node-multi-hub-cookie-targets.md) | node 本地初始化解耦、多 hub 连接与源节点主导的 cookie 目标 | 已接受（部分由 0016、0018 修订） |
| [0016](0016-native-cookie-sync.md) | 移除 agentcookie 远程同步，改由 abx 节点网络原生传输 cookie | 已接受（参数/默认行为部分由 0024、0025 修订） |
| [0017](0017-trusted-node-network.md) | 节点网络信任模型（审批即信任） | 已接受（资源授权部分由 0018 补充） |
| [0018](0018-unified-node-peers-and-chrome-access.md) | 统一 `[[node.peers]]` 资源授权与 Chrome 入站 allowlist | 已接受 |
| [0019](0019-hub-as-first-class-node.md) | hub 作为一等 node（统一客户端身份与 self-uplink） | 已接受 |
| [0020](0020-keychain-auth-pause-and-setup.md) | macOS 钥匙串未授权时暂停后台 cookie 导出并提供一次性授权 | 已接受（外部读取器实现由 0029 取代） |
| [0021](0021-stable-node-uid-and-display-name.md) | 节点稳定 uid 与可修改显示名分离 | 已接受 |
| [0022](0022-chrome-devtools-active-port.md) | 适配 Chrome 144+ 的 DevToolsActivePort 远程调试端点 | 已接受 |
| [0023](0023-session-persistent-abw-forwarder.md) | `abw --cdp node://` 使用 session 级常驻本地转发器 | 已接受（入口由 0026 修订） |
| [0024](0024-remove-abw-local-cookie-export.md) | 移除 `abw` 本机 Chrome Cookie 导出/注入，保留跨节点快照同步 | 已接受（参数/默认行为部分由 0025 修订） |
| [0025](0025-abw-profile-node-namespace.md) | `abw` 用 `node:<source-uid>` 区分远端 `--state` 快照与托管 `--profile`，取消隐式默认 source | 已接受 |
| [0026](0026-abw-cdp-node-scheme.md) | `abw` 删除 `--remote` / `--node`，节点 Chrome 改用 `--cdp node://...`，停止自动注入 `--pin-tab` | 已接受 |
| [0027](0027-cookie-source-event-watcher.md) | cookie source 改为事件驱动的 fs watcher（对齐 agentcookie） | 已接受 |
| [0028](0028-cookie-pull-control-plane.md) | sink 主动补拉（pull）走控制面，`abw` 按 TTL 自动补拉 | 已接受 |
| [0029](0029-native-chrome-cookie-reader.md) | 内置 macOS Chrome Cookie 读取与钥匙串授权（替换外部 agentcookie 二进制；Linux 扩展见 0030） | 已接受 |
| [0030](0030-linux-chrome-cookie-source.md) | Linux Chrome Cookie source 支持（Secret Service v11 + basic/v10） | 已接受 |
