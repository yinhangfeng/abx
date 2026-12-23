# 0021：节点稳定 uid 与可修改显示名分离

- 状态：已接受
- 日期：2026-12-22
- 后续变更：`abw` 的 `--node` 入口已改为 `--cdp node://...`，`--remote` 已移除；详见 [ADR 0026](0026-abw-cdp-node-scheme.md)。
- 相关：`docs/adr/0015-node-multi-hub-cookie-targets.md`、`docs/adr/0018-unified-node-peers-and-chrome-access.md`、`docs/adr/0019-hub-as-first-class-node.md`、`crates/abx-core/src/{config.rs,node.rs}`、`crates/abx/src/tunnel/{enroll.rs,hub.rs,node.rs,client.rs,mod.rs}`、`crates/abx/src/{cookie_sync.rs,node_client.rs,bin/abx.rs,bin/abw.rs}`

## 背景

1. 早期 `[node].id` 同时承担「物理身份」与「人类可读显示名」：hub 注册表以 `node_id` 为键、客户端按 hub 本地名派生密钥、peer 按 `hub` 本地名与 `node_id` 匹配 allowlist。节点或 hub 一旦改名，就会导致密钥不一致、审批记录失配、peer 授权失效。
2. `abx node hub add <本地名> <地址>` 还要求用户额外维护本地 hub 别名；同一节点连接多个 hub 或同一网络多个同名 hub 时，本地别名与显示名的关系容易混淆。
3. 用户明确选择方案 B：以不可变稳定 `uid` 标识物理节点，`[node].id` 仅作可修改、网络内唯一的显示名；hub/node 改名不应影响密钥、审批、token 与已绑定连接；多 hub 同名时用 uid/地址消歧。

## 决策

1. **稳定身份派生**：`NodeConfig.uid` 保存不可变稳定 uid；缺省时由 `node_key` 确定性派生 `node_uid_from_key(key) = "u" + sha256("abx-node-uid-v1\0" || key)[0..8]` 的 hex（兼容无 key 的旧配置时回退显示名）。`[node].id` 仅作显示名，必须通过节点名格式校验且网络内唯一；`hub` 保留名由 hub 自身占用，成员节点不能使用 `"hub"` 或与当前 hub 显示名冲突。新增 `abx node rename <new-id>` 与 `abx hub rename <new-id>` 修改本地显示名（hub 改名检查不与成员节点重名），稳定 uid、密钥、审批记录与已绑定 peer 不变。
2. **配置模型**：`NodeHub` 改为 `{uid, name, key_salt, address, network_token}`；`name` 是 hub 当前显示名快照可随重连刷新，路由按 `uid`（`canonical_id()`）进行，`key_salt` 保存旧配置沿用的本地名盐以保持旧派生密钥不变。`NodePeer` 增加 `node_uid` 绑定目标稳定身份，`hub` 存 hub uid；`normalize_peer_links` 在配置加载/刷新时迁移旧字段。
3. **Hub 发现与握手**：`abx node hub add <host[:port]>` 不再接收本地名，先连接 hub 交换 `HubInfo { } / HubInfoOk { node_id, node_uid }` 读取当前显示名与稳定 uid，再写入 `[[node.hubs]]` 并自动创建指向 hub 自身的 peer；同名 hub 允许并存，`remove`/`--hub`/`abw --node <hub>/<node>` 按 uid、当前显示名或地址匹配，匹配多个时必须用 uid 或地址消歧。重复地址或已在配置中的 hub uid 拒绝重复添加。
4. **协议 v3 与路由**：节点协议版本升到 3；`Register`/`Enroll` 携带 `node_uid`，`RegisterOk`/`EnrollOk` 返回 `hub_id`/`hub_uid`，`LookupOk` 返回 `node_uid`；线协议 `source_node` 改为稳定 uid（hub 自身 = hub uid，不再用字符串 `"hub"` 冒充身份），`target_node` 内部统一解析为 uid；`Lookup` 对未登记/未迁移 uid 的节点返回明确错误，`peer add` 通过 `Lookup` 绑定目标 uid；hub 自身在管理/peer 目标中仍保留 `"hub"` 别名。hub 在线表与中继表按 uid 存储，节点重连或改名时同 uid 覆盖/更新显示名。
5. **Hub 注册表与密钥稳定**：`NodeRecord` 增加 `node_uid`，按 uid 绑定密钥摘要、审批状态与 token；旧注册表（无 uid）按 `node_id` + 唯一 `key_hash` 自动迁移，迁移后改显示名只更新 `node_id` 并保留 approved/revoked、密钥摘要与在线状态。新连接按 hub uid 作为密钥盐派生；旧 `NodeHub.key_salt` 保留原名称派生。密钥摘要与审批校验永远按 uid，改显示名不会重置审批。
6. **Node 运行时与 CLI**：旧配置无 `node_key` 时按 `resolved_uid` 回退；node 握手/注册响应异步持久化 hub 最新 `name`/`uid`；源身份 `source_id` 改为节点稳定 uid，目标 peer 按 `node_uid` 匹配并兼容旧 `node_id`；旧 `NodeHub` 借用本地名派生的 token 槽位随 uid 槽位统一。`abw --node`、`abx connect`、`abw nodes`、`status`/`doctor` 与 cookie source 均按 uid 身份选择路由；多 hub 同名歧义报错退出 2，不静默选中之一。
7. **Cookie 兼容迁移**：source 仍以稳定 uid 作为 `CookieEnvelope.sourceId`（参与 MAC）；可选携带旧显示名提示 `legacySourceId`（不参与 MAC），sink 在收到旧 token 认证成功的推送后，把原本指向旧显示名的 `<sources>/default` 指针原子迁移到新 uid；旧 sidecar 目录保留，不删除历史快照。不同节点 uid 不同，因此不再因显示名重复共用 source 目录。
8. **文档与测试**：更新 README、内嵌 abx skill、配置模板注释与 PRD/DESIGN；补单测/集成测试覆盖 uid 派生、旧配置/注册表迁移、hub 发现、多 hub 同名消歧、hub/node 改名保留密钥与审批、旧 source 默认指针迁移。

## 备选方案与放弃原因

- **方案 A：直接禁止改名（id 不可变）**：实现最简单，但不能满足用户对机器改名/显示名可读性的需求；用户明确选 B。
- **要求用户为每个 hub 维护本地别名并在改名后手工更新**：把身份管理工作转嫁给用户，容易造成密钥/授权失配，且多 hub 重名时仍需另一套消歧键；放弃。
- **把 uid 作为用户可见主名称（不再保留显示名）**：可读性差，日常命令、peer/审批输出都难辨认；保留显示名作为可改人类标签，uid 只做底层稳定键。
- **hub 下发的 token 与密钥按显示名派生后改名即重新审批**：改动会破坏既有审批并造成连接中断，不符合“改名不影响连接”；以 `key_salt` 保留旧盐解决兼容。

## 后果

- 正面：hub/node 可安全改名，审批、token、已批准密钥、peer 授权与连接绑定保持稳定；`node hub add` 不再要求本地别名，自动发现显示名与 uid；同名多 hub 可并存并用 uid/地址明确选择。
- 负面 / 限制：配置、注册表与协议新增字段，旧客户端/旧 hub 需同时升级到协议 v3（旧 hub 没有 HubInfo/uid 握手，新旧混用会报协议/字段错误）；旧注册表缺 uid 且多记录共享同一密钥摘要时无法唯一迁移，必须由节点重新上线绑定（真实部署每节点独立密钥，通常不存在）；旧 peer 若在升级前未绑定 `node_uid` 且从未重连/重建，目标改名后可能仍按旧显示名匹配，需 `abx node peer add` 重建（或目标上线后由 hub 刷新）；旧 sink 中按显示名命名的历史 sidecar 目录保留但不再更新默认指针，默认已迁移到 uid。
