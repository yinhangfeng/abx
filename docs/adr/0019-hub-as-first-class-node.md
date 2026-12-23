# 0019：hub 作为一等 node（统一客户端身份与 self-uplink）

- 状态：已接受
- 日期：2026-12-22
- 后续变更：`abw` 的 `--node` 入口已改为 `--cdp node://...`，`--remote` 已移除；详见 [ADR 0026](0026-abw-cdp-node-scheme.md)。
- 相关：`docs/adr/0011-node-key-enrollment.md`、`docs/adr/0015-node-multi-hub-cookie-targets.md`、`docs/adr/0018-unified-node-peers-and-chrome-access.md`、`crates/abx-core/src/config.rs`、`crates/abx/src/{node_client.rs,config.rs,init.rs,tunnel/*,bin/abx.rs,bin/abw.rs}`

## 背景

1. 目标部署中，Linux 机器的 `abx --as hub` 运行节点网络（`[node].id = "hub-a"`、`[node].network_token`、监听 `0.0.0.0:7940`），Mac 作为已批准的普通 node 运行 `abx node`，配置 `chrome_access = "allowlist"`，`[[node.peers]]` 中允许来源 `hub = "hub-a"`、`node_id = "hub"`、`allow_chrome = true`。
2. 旧模型的不对称：`abx init --as hub` 在 `resolve_node_key` 对 hub 返回 `None`，并清空 `[[node.hubs]]`；因此 hub 没有 `node_key`、没有上游路由，`abw nodes` / `abw --node` / `abx connect --node` 在 hub 机上直接报「尚未配置 hub」。同时 `source_node = "hub"` 的服务端校验只接受 loopback 并用空密钥摘要标记身份，`GrantStore::consume` 也专门接受 `source_node == "hub" && key.is_empty()`。结果就是：目标 Mac 已允许 `hub-a/hub`，但 hub 命令行无法发起可核验的客户端身份。
3. 绕行方案（另建 `hub-a-cli` 普通节点配置、独立数据和 systemd 服务、重新审批）会引入第二套配置/服务与重复审批，违背“网络上的节点间可以相互通信，hub 连 node 与 node 连 hub 没有区别”的模型，不采用。
4. `[[node.peers]]` 的本意是本机资源授权表（出站 `send_cookie`、入站 `allow_chrome`，`node_id = "hub"` 表示 hub 自身），不是路由表；`node_key` 是 ADR 0011 引入的节点本地身份根密钥（普通 node 保存于 `[node].node_key`，hub 的审批注册表只保存其派生密钥的 SHA-256 摘要），`network_token` 是连接鉴权的共享令牌。

## 决策

1. **统一身份模型**：所有节点网络主体（普通 node 与 hub）都拥有 `node_id` 与 `node_key`。hub 在自身网络中的保留来源身份仍为 `source_node = "hub"`，`[node].id`（如 `hub-a`）继续作为设备标识与 self-uplink 显示/派生名称。hub 是 self-approved：其身份不写入 `hub-nodes.json`，也不需要 `abx hub approve hub`。
2. **统一密钥派生**：新增纯逻辑客户端抽象 `node_client::resolve_uplinks`。普通 node 对每个 `[[node.hubs]]` 得到 `ClientUplink { name = hub.name, address = hub.address, token = hub.network_token, source_node = [node].id, node_key = derive_hub_node_key(root, hub.name) }`；hub 得到一条 self-uplink：`name = [node].id`（不满足 hub 名称格式时稳定回退为 `"hub"`）、`address = loopback_listen_address([node].listen)`、`token = [node].network_token`、`source_node = "hub"`、`node_key = derive_hub_node_key(root, name)`。`loopback_listen_address` 将 `0.0.0.0` 映射为 `127.0.0.1`、`::` 映射为 `::1`，已绑定的回环地址保持不变；绑定具体非回环 IP 或无法保证回环的主机名时明确报错，不放宽 loopback 约束。hub 服务端以同一公式计算并在 `HubState` 保存 `hub_key_hash = key_hash(derive_hub_node_key(root, [node].id))`（由 `cmd_hub` 在迁移后传入），保证与 `--id` 运行时覆盖无关、客户端与服务端一致。
3. **统一客户端入口**：`abx connect`、`abw nodes`、`abw --node` 全部通过 `NodeClient` 解析出的 uplink 列表工作，`--hub` 按名称或地址选择；hub 角色只有 self-uplink，不再检查/伪造 `[node].hubs`。`abx node hub list` 在 hub 角色下展示该 self-uplink（JSON 带 `role` 与 `self: true`），`hub add/remove` 明确拒绝并提示无需上游 hub；`abx status --json` 增加 `node.role`；`abx doctor` 对 hub 展示 role/self-uplink 并检查 `node_key`。
4. **统一授权与一次性 grant**：保留 `source_node = "hub"` 仅允许来自 loopback 的限制；在此基础上服务端强制校验 hub 来源携带的 `node_key` 摘要等于非空 `hub_key_hash`（空密钥、伪造密钥返回 `InvalidIdentity`；非 loopback 直接 `Forbidden`）。`GrantStore::consume` 删除 `source_node == "hub" && key.is_empty()` 特判，所有来源都必须呈现与 grant 中非空 `source_key_hash` 匹配的 `node_key`；仍保留 30 秒 TTL、单次消费、绑定 hub/source/port、校验失败不烧毁 grant、目标节点消费时实时读取配置复核策略，以及 `ListChrome` 对 hub 来源排除 hub 自身的规则。目标节点现有 allowlist 匹配完全不变：Mac 仍以 `hub = "hub-a"`、`node_id = "hub"`、`allow_chrome = true` 放行，不需要改 peers 或改成 `chrome_access = "all"`。
5. **配置与迁移**：`NodeConfig` 新增可选字段 `role: Option<NodeRole>`（`"hub" | "node"`，serde default 缺省），`abx init --as hub|node` 总是写入对应角色；`resolve_node_key` 不再对 hub 返回 `None`，hub 与 node 一样保留已有 `node_key` 或生成新的 64 位 hex 根密钥；`build_node_config` 下 `--as hub` 仍清空不需要的上游 `[[node.hubs]]`，但保留已有 `[[node.peers]]` 与 `node_key`。旧版 hub 配置（`role` 缺失、`[[node.hubs]]` 为空、`network_token` 非空、`node_key` 缺失）在 `abx hub` 启动（`ensure_hub_startup`）或客户端命令加载（`ensure_hub_client_config` / `load_for_node_client`）时迁移：持配置 `.lock`、重新读取、只补 `role = "hub"` 与缺失的 `node_key`、校验合并结果可解析后以 0600 原子写回。迁移保留 `id`/`listen`/`network_token`/peers/其他配置与注释、不轮换 token、不修改 `hub-nodes.json`、幂等；普通 node 配置与“有 `node_key`+hubs 的混合/测试配置”不改写。显式 `abx hub` 启动对缺 `node_key` 的 hub 形态同样补 key；新版 hub 服务只需重启一次即加载新校验逻辑与迁移后的配置，普通节点无需升级/改配置，重新连接也不需要重新审批。
6. **协议与兼容**：不改变线上消息字段与协议版本（仍为 v2），`source_node = "hub"`、`Authorize`/`ListChrome`/`GrantStore`/`Enroll`/`Register`/token 轮换语义保持；变化仅在于 hub 来源从“loopback + 空摘要”收紧为“loopback + 非空派生密钥摘要”。因此新旧 CLI/hub 混用时，普通 node 路径兼容，但 hub 本机作为客户端需要新版 hub 与新版 CLI 同时就位并重启 hub。文档（README/PRD/内置 `crates/abx/skills/abx/SKILL.md`）、ADR、CLI 输出、doctor/status 同步更新。

## 备选方案与放弃原因

- **只在 CLI 里给 hub 加特例路由并继续复用 `source_node = "hub"` + 空密钥摘要**：改动小但保留身份不对称与空摘要特判，目标节点还要接受无密钥 grant，后续每个新命令都要重复特判；用户明确否决，放弃。
- **放宽 `source_node = "hub"` 到远端或用网络 token 直接替代身份校验**：任意持有共享 token 的远端都可冒充 hub，破坏 loopback 安全约束与 allowlist 来源语义；放弃。
- **给 hub 再建一个普通 node 身份/配置/服务并单独审批**：需要第二套配置文件、数据目录、systemd/launchd 服务与重新审批，运维复杂且违背统一模型；放弃。
- **把目标 Mac 改成 `chrome_access = "all"` 绕过 allowlist**：降低目标安全边界且不解决 hub 客户端身份缺失；放弃。

## 后果

- 正面：hub 与 node 使用同一套 `node_id + node_key` 身份、派生、授权与 grant 语义；hub 本机无需额外交付即可 `abw nodes` / `abw --node` / `abx connect --node` 访问 Mac 等节点；现有 Mac 审批、peers、Cookie 同步权限与 hub token/审批全部保留；旧 hub 配置升级时自动原地迁移。
- 负面 / 限制：仍受 ADR 0017 的“审批即信任、明文 TCP”边界约束，`node_key` 不是传输层身份挑战，仅用于授权/审批绑定；hub 的 self-uplink 只能回环访问自身控制面，若把 `[node].listen` 绑到具体非回环 IP 则需改为通配或回环地址；迁移会一次性生成并写入 hub `node_key`（0600），升级后必须重启一次 hub 服务使新校验逻辑生效；hub 本机来源与旧版 hub/CLI 混用会被拒绝，需要同步升级；`hub-nodes.json` 不含 hub 自身条目，多 hub 场景下各 hub 的 self 身份相互独立。
