# 0015：node 本地初始化解耦、多 hub 连接与源节点主导的 cookie 目标

- 状态：已接受；逐目标服务由 [0016](0016-native-cookie-sync.md) 替代。下文的旧 CLI 和自动发送默认值已由 [0018](0018-unified-node-peers-and-chrome-access.md) 修订：新 hub 需要显式授权才会收到 cookie。
- 日期：2026-12-21
- 后续变更：`abw` 的 `--node` 入口已改为 `--cdp node://...`，`--remote` 已移除；详见 [ADR 0026](0026-abw-cdp-node-scheme.md)。
- 相关：`docs/adr/0011-node-key-enrollment.md`、`docs/adr/0012-unified-node-network-cookie-remote.md`、`docs/adr/0013-derive-agentcookie-shared-secret.md`、`crates/abx-core/src/config.rs`、`crates/abx/src/init.rs`、`crates/abx/src/cookie_sync.rs`、`crates/abx/src/tunnel/node.rs`、`crates/abx/src/bin/abx.rs`

## 背景

1. `abx init --as node --hub <host:port>` 把本地节点初始化与连接 hub 绑在一起，无法先初始化再按需连接多个 hub；`--as` 默认是 `node`，不应强制 `--hub`。
2. 旧模型把 cookie 开关绑在 `NodeHub` 连接条目上，只能做“每个 hub 一份 source”。但任意两个经同一 hub 接入的节点之间都可以同步 cookie，同步关系本质上应由**源节点**决定向哪些**目标节点**推送，而不是由 hub 连接隐式决定，而且要能默认开启、按目标关闭/开启/增删。

## 决策

1. **初始化与连接解耦**：`abx init --as node`（缺省角色）只做本地配置、生成 `node_key`、安装服务，不再接受 `--hub`。`abx node hub add <name> <host:port>`、`list [--json]`、`remove <name>` 单独管理多个 `[[node.hubs]]` 条目（`name`/`address`/`network_token`）；每个 hub 独立申请密钥（`derive_hub_node_key(root_key, hub_name)`）、独立 token 槽位与控制连接。
2. **源节点主导的 cookie 目标列表**：`NodeConfig` 新增独立的 `[[node.cookie_targets]]`（`NodeCookieTarget { name, hub, node_id="hub", enabled=true }`；后续见 ADR 0016 移除 `listen_port` 与逐目标服务）。`NodeHub` 只保留连接信息。`hub add` 默认追加并启用一个指向该 hub 自身（`node_id="hub"`）的默认目标，名称优先取 hub 名（冲突时自动加后缀）；`hub remove` 级联删除该 hub 的 targets。
3. **目标管理 CLI**：`abx node cookie list [--json]`、`add <name> <hub>/<node_id>`、`remove <name>`、`on <name>`、`off <name>`；快捷命令 `abx node hub cookie <hub> on|off` 开关该 hub 自身的默认目标（不存在且 `on` 时可补建）。`node_id` 为 `"hub"` 表示 hub 自身，其余为经该 hub 路由的任意节点。`abx node hub list --json` 只输出 hub 连接信息，cookie 目标由 `abx node cookie list --json` 输出。
4. **每个目标独立 source 服务**：每个启用目标按顺序获得本地端口（显式 `listen_port` 优先，否则 9999、10000…），生成独立 `~/.config/agentcookie/targets/<name>/source.yaml`（`sink.url=http://127.0.0.1:<port>`，`security.shared_secret` 由所属 hub 的 network token 派生）与 LaunchAgent `com.yinhangfeng.agentcookie-source.<name>`（日志 `agentcookie-source-<name>.log`）。`abx node` 为每个启用且 hub 存在的目标绑定本地转发器，经该 hub 路由到 `<node_id>:9998`。关闭/移除目标或移除 hub 后重新生成配置并停止、清理对应托管服务；目标变更后重启 `abx-node` 应用新转发。
5. **多 hub 一致性**：node 的多 hub 任务并发持久 token/刷新 cookie 配置时用进程内锁串行化，避免配置文件互相覆盖。
6. **CLI 路由选择**：单 hub 时 `abw --node <id[:port]>` / `abx connect --node <id>` 可省略 hub；多 hub 时必须用 `abw --node <hub>/<node_id>[:port]` 或 `abx connect --hub <名称|地址> --node <id>` 指定路由。

## 后果

- 正面：node 可先初始化、后连接任意多个 hub；cookie 同步关系直观落在源节点上，默认每个新 hub 自身开启，可细粒度按目标节点开关并支持任意节点作为 sink；各目标配置/服务隔离，互不影响。
- 负面 / 限制：每个启用的 cookie 目标多一份 LaunchAgent 与本地端口；`node_id="hub"` 是保留给 hub 自身的别名（真实节点不能以 `hub` 作为该 hub 下目标名）；agentcookie sink 单实例仅支持一个 `security.shared_secret`，同一 sink 节点同时连接多个不同 token 的 hub 时仅按首个已获批 hub token 派生密钥，跨 hub 同步到该 sink 需保持 token 一致或只连接一个 hub。
