# 0018：统一 `[[node.peers]]` 资源授权与 Chrome 入站 allowlist

- 状态：已接受
- 日期：2026-12-22
- 后续变更：`abw` 的 `--node` 入口已改为 `--cdp node://...`，`--remote` 已移除；详见 [ADR 0026](0026-abw-cdp-node-scheme.md)。
- 相关：`docs/adr/0015-node-multi-hub-cookie-targets.md`、`docs/adr/0017-trusted-node-network.md`、`docs/DESIGN.md` 3.4 / 3.9 / 3.12、`crates/abx-core/src/{config.rs,node.rs,wrapper.rs}`、`crates/abx/src/tunnel/*`

## 背景

1. 原 cookie 目标表 `[[node.cookie_targets]]` 只表达“源节点向谁推送 cookie”；用户需要支持“某个节点只允许指定节点连接自己的 Chrome”，并明确要求 Chrome 授权与传 cookie 类似、后续可以整体调整 cookie 方案。
2. 安全边界澄清：**cookie 是否外泄由发送方（源节点）决定**，sink 接收端不做来源白名单（“别人推过来我不用就是了”）；而 **谁能访问某节点的 Chrome 由目标节点决定**。两者都是“本机对某对端节点的授权”，应统一到一张表。
3. 希望保留默认向后兼容（未启用 allowlist 的既有部署不受影响），同时不保留旧 `abx node cookie` 命令族，避免双套配置长期并存。
4. 资源授权仍需在信任模型（ADR 0017：已批准节点互信、不做传输层加密）内实现：只做必要的身份校验与一次性授权，不引入 Noise/mTLS/每节点公钥体系。

## 决策

1. **统一 `[[node.peers]]`**：`NodePeer { name, hub, node_id = "hub", enabled = true, send_cookie = false, allow_chrome = false }`。
   - `send_cookie` 是**出站** cookie 授权：`enabled && send_cookie` 的 peer 才会收到 source worker 的推送；默认 `false`，新 hub 的默认 peer 也保持 `false`。入网审批不代表同意共享登录态；仅在源节点显式授权后推送。此修订不更改已有 peer 的选择。
   - `allow_chrome` 是**入站** Chrome 授权：仅在目标节点 `chrome_access = "allowlist"` 时生效，要求 `enabled && allow_chrome` 且 `hub`/`node_id` 匹配来源。
   - 删除旧 `[[node.cookie_targets]]` 配置段与 `NodeCookieTarget` 类型；读取旧配置时在 `Config::parse` 中**内存迁移**为 `[[node.peers]]`（`send_cookie = true`）。**不保留旧 `abx node cookie` 命令**；统一使用 `abx node peer list|add|set|on|off|remove`。
2. **Chrome 入站策略 `[node].chrome_access`**：`"all"`（默认；所有已批准节点均可访问本机允许转发端口）或 `"allowlist"`（仅命中的 peer）。cookie sink 端口 9998 不受 allowlist 限制（由源节点 `send_cookie` 控制）。`abx node chrome-access [all|allowlist]` 查看/设置，配置实时读取，修改后无需重启目标节点。
3. **Hub 身份校验**：节点注册 `Register` 必须携带 `node_key`，hub 以 `registration_allowed_with_key` 校验 `approved` 且 `key_hash` 匹配（错误返回 `InvalidIdentity`）；控制连接每 5s 复查审批/key/token。`Authorize`/`ListChrome` 同样校验来源身份：`source_node = "hub"` 仅允许本机回环；普通节点需合法节点 id 且在 hub 的 approved 记录中密钥匹配。协议版本升级为 v2。
4. **目标节点一次性 grant**：allowlist 模式下连接方先向 hub 发 `Authorize {source_node, node_key, target_node, target_port}`；hub 校验来源身份并取得 approved 记录的密钥摘要 `source_key_hash`。目标为 hub 自身时由 hub 本地策略判定并签发，否则 hub 向在线目标发 `AccessRequest {request_id, source_node, source_key_hash, target_port}`，目标按当前配置 `ChromePolicy::decide(hub, source, port, allowed_ports)` 判定并 `GrantStore::issue` 返回 grant。grant 为 16 字节 CSPRNG（32 位 hex），`GRANT_TTL_SECS = 30` 秒，绑定 hub 名称（若有）、来源节点、来源密钥摘要与目标端口，单次消费即失效，最多保留 1024 条 pending（满额淘汰最早过期条目，避免占满阻塞）。`Connect`、`RelayOpen`、`RelayRequest` 均携带 `source_node` 与 `node_key`，目标节点消费 grant 时校验呈现者节点 id 与 `key_hash(node_key)` 摘要，校验失败不消耗 grant；消费后按当前策略复核，保证撤销 `allow_chrome` 或切回策略立即生效。直连路径被拒绝时客户端自动 `Authorize` 后重试直连/中继；若携 grant 直连失败（目标可能已消费 grant），改走中继时重新按需申请新 grant，不复用旧 grant。
5. **查询能力**：`abw nodes [--hub <HUB>] [--all] [--json]` 通过 `ListChrome` 查询 hub 自身及已批准节点的在线/允许/Chrome 监听状态（排除查询者自身，按 node_id 排序；默认只显示 `online && allowed`）；`abw cookie-sources [--json]` 查看 sink 上可用 source 与默认 source。`abw --node`（及 `abx connect`）使用本机 `[node].id` 与按 hub 名派生的 `node_key` 作为来源身份，缺身份时报错退出。
6. **文档与兼容**：`abx status` 的 node 字段改为 `chromeAccess` 与 `peers[{name,hub,nodeId,enabled,sendCookie,allowChrome}]`；`abx node hub add` 默认创建 peer，`hub remove` 级联删 peers；不保留旧 CLI，配置迁移仅覆盖数据格式。

## 备选方案与放弃原因

- **继续单独维护 cookie targets 表并新增 chrome_allowlist 配置**：两套表都要重复 peer 名称/hub/node_id/enabled，CLI 与文档分裂，容易不一致；放弃。
- **接收端也做 cookie source 白名单**：与用户明确的安全判断相反（接收端“收到也不用”不构成泄漏；泄漏点是发送端），且会要求每个 sink 重复配置来源，增加运维负担；放弃。
- **每次 `Connect`/`RelayRequest` 都让 hub 在线向目标查询策略（无 grant）**：需要同步 RPC、额外延迟与失败路径，且难以约束中继链路；一次性短 TTL grant 更简单并覆盖直连/中继两条路径；放弃无状态查询方案。
- **引入 Noise/mTLS/逐节点公钥 ACL**：超出当前可信设备网络范围，维护成本高；沿用 ADR 0017 由部署层加密，仅做必要的 `node_key` 身份校验与 grant；放弃。

## 后果

- 正面：一张 `[[node.peers]]` 同时表达 cookie 出站与 Chrome 入站授权，CLI/状态/文档一致；`send_cookie` 明确安全边界（默认关闭）；`allow_chrome` 可按目标节点精细限制来源，并支持实时撤销；旧配置自动迁移。
- 负面 / 限制：共享 `network_token` 仍可被同 hub 内已批准节点用于控制连接与其他端口，allowlist 只能约束目标节点转发（以及 grant 签发）；同一 hub 内恶意已批准节点仍可向 sink 推送 cookie（只是可被配置 `send_cookie` 控制出站，不阻止其他节点主动发送）；grant 表上限 1024，TTL 30s；配置迁移仅在内存，不自动重写文件，长期仍建议运行 CLI 重新生成配置；不提供旧 `abx node cookie` 命令，升级后需改用 `abx node peer`。
