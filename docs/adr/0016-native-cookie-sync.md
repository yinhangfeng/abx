# 0016：移除 agentcookie 远程同步，改由 abx 节点网络原生传输 cookie

- 状态：已接受（`abw` 参数与默认行为由 0024、0025 修订）（取代 [0013](0013-derive-agentcookie-shared-secret.md)，并修订 [0015](0015-node-multi-hub-cookie-targets.md) 的逐目标转发与服务设计）
- 日期：2026-12-21
- 相关：`docs/adr/0012-unified-node-network-cookie-remote.md`、`docs/adr/0015-node-multi-hub-cookie-targets.md`、`crates/abx/src/cookie_sync.rs`、`crates/abx-core/src/{config.rs,registry.rs,wrapper.rs}`、`crates/abx/src/tunnel/{node.rs,hub.rs}`、`crates/abx/src/{inject.rs,watch.rs,init.rs,templates.rs,status.rs,doctor.rs}`、`crates/abx/src/bin/{abx.rs,abw.rs}`

## 背景

1. 多 hub/多 source 模型下，同一 sink 可能接受来自不同 hub（不同 `network_token`）的 source 推送；但 agentcookie sink 单实例只支持一个 `security.shared_secret`，只能使用首个已获批 hub 的 token 派生密钥，形成不可接受的限制。
2. 节点间连接、认证、直连/中继都已经由 abx 节点网络提供；继续保留 agentcookie 的 source/sink 守护进程、独立本地转发端口、`source.yaml`/`sink.yaml` 与 `shared_secret` 派生，只是重复实现传输层并增加配置与服务数量。
3. 用户确认：允许多个 source 推同一 sink；首个成功连上并完成推送的 source 作为默认，其他 source 的 cookie 也保存，`abw` 使用时显式指定；短期继续写 `~/.agentcookie/cookies-plain.db` 同款 SQLite sidecar schema。

## 决策

1. **agentcookie 收敛为本机读取器**：`agentcookie` 仅由 source（通常 macOS node）在 Chrome cookie 变化时以 `agentcookie --config-dir ~/.config/agentcookie export` 导出 JSON；删除 agentcookie source/sink 配置、服务、`shared_secret` 派生、token 轮换后的刷新与本地代理转发。`abx agentcookie` 透传包装保留。
2. **abx 原生传输与认证**：source 的 `abx node` 内置 worker 监听本机 Chrome Cookies DB mtime，变化时导出完整快照；对每个启用的 `[[node.cookie_targets]]` 目标，用该目标所属 hub 的 `network_token` 通过 `open_tunnel(hub_addr, token, target_node, 9998)` 经节点网络直连或中继到目标 node 的 `127.0.0.1:9998`。应用层使用 SHA-256 CTR 风格密钥流 + HMAC-SHA256（encrypt-then-MAC，域分离 `abx-cookie-sync-v1`，token 派生 enc/mac 子密钥，16 字节随机 nonce），帧为 4 字节大端长度 + JSON `CookieEnvelope`，上限 32 MiB。不新增加密依赖。
3. **sink 内置服务与多源存储**：`abx hub` / `abx node` 在 `cookie_sync = "sink"`（且 allowed_ports 含 9998）时自身监听 `127.0.0.1:9998`，每次请求实时读取配置，用自身 `network_token` 与各 `[[node.hubs]].network_token` 依次尝试验证/解密（兼容 hub token 轮换与多 hub 不同 token）。按 `source_id`（source 的 `[node].id`）原子写入 `<home>/.agentcookie/sources/<source_id>/cookies-plain.db`（0600、目录 0700，完整快照替换，空快照可清空）；首个成功推送的 source 原子写入 `<home>/.agentcookie/sources/default` 且不再改变；其他 source 独立保留。sidecar 保持 Chrome 兼容 `cookies` 表字段，`validate_source_id` 限制 `[A-Za-z0-9_.-]`、长度 ≤64、不得为 `default` 或 `.` 开头。
4. **多 source 使用方式**：默认 source 的 sidecar/state 路径保持兼容（无默认标记时回退旧 `~/.agentcookie/cookies-plain.db` / `ABX_SIDECAR_DB`；state 为 `~/.cache/abx/state.json`）；非默认 source 的 state 为 `~/.cache/abx/states/<source_id>.json`。`abw --cookie-source <id>`（或 `ABX_COOKIE_SOURCE`）选择 source，缺失显式 source 快照退出 1；`abx sync|watch|inject --source <id>` 支持指定 source；注册表记录 `cookieSource`，watcher 跳过不匹配 session（`other-source`）；默认 `abx watch` 只监听默认 source，非默认 source 需单独运行 `abx watch --source <id>`。
5. **移除每目标独立转发与残留服务**：`NodeCookieTarget` 删除 `listen_port`；不再生成 `source.yaml`/`sink.yaml`、`agentcookie-source.<name>` LaunchAgent、`agentcookie-sink.service` 或 `abx-sink`；`abx init` 清理历史 abx 托管旧服务（只清理带 managed 标记文件），sink 仅额外安装 `abx watch`。`refresh_cookie_sync` 保留为兼容 no-op。

## 后果

- 正面：彻底解除 agentcookie sink 单密钥限制，同一 sink 可接受多个 hub token 下的多个 source；每个 source 的快照独立保存且首个成为默认；减少外部进程、YAML 配置与本地转发端口，cookie 同步完全走 abx 节点网络并具备应用层加密/完整性认证。
- 负面 / 限制：应用层加密为自实现 SHA-256 密钥流 + HMAC-SHA256（无 AEAD，依赖正确实现与随机 nonce，测试覆盖往返/篡改/错 token/改 source_id）；`source_id` 直接使用节点 id，不同 hub 下相同 id 会共用 sink 目录，建议全网节点 id 唯一；默认 source 以“首个成功推送”为准；sink 不做按 hub/source 的写入隔离（接受其配置的全部 token）；source worker 仅在 node 角色运行（hub 自身作为 source 暂未支持）；配置文件中的 token 轮换后 sink 实时读取生效，source 下一轮推送使用最新 token。
