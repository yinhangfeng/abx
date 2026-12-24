# ADR 0028：sink 主动补拉（pull）走控制面，`abw` 按 TTL 自动补拉

- 状态：已接受
- 日期：2026-12-24

## 背景

push 是 source 笔记本离线场景的 durability 主路径，但它有两个空窗：

1. source 在线后，Chrome Cookie 一直没有变化：source 不会重新推送，新 sink 或丢失 sidecar 的 sink 拿不到快照。
2. sink 本地快照过期，但还没到下一次 source 事件。

需要一个由 sink 发起、能立即让 source 重推一次的补拉机制，同时不新增 source 端口、不引入第二套加密路径。

## 决策

### 1. 控制面 refresh + 现有 push 传输

sink 执行 `abx cookie pull --node <source>`（或 `abw` 发现快照过期）时：

1. sink 查 hub `HubInfoOk.capabilities`，确认包含 `cookie_refresh_v1`。
2. sink 向 hub 发 `CookieRefresh { source_node, node_key, target_node, sent_at, nonce }`；`nonce` 在 5 分钟窗口内去重，`sent_at` 超出 ±120 秒直接拒绝。
3. hub 校验 sink 身份，解析 source；source 不在线或没有能力时直接报错。source 只在本机确实是 `cookie_sync=source` 且 worker 已启动时才在 `Register` 声明 `cookie_refresh_v1`。同一 target 已有在途补拉时，hub 直接拒绝重复请求，避免 source 连续导出/推送。
4. hub 向 source 发 `CookieRefreshRequest { request_id, requester_uid, requester_node_id, hub_uid }`。
5. source 检查自身 `cookie_sync=source`，在 `[[node.peers]]` 中找 `enabled && send_cookie` 且匹配 requester uid / 显示名与 hub uid 的 peer。
6. source worker 强制给该 peer 推一次；DB 签名变化才 export，否则复用缓存。`force_all` 只用于启动首推，pull 路径不会强制重导。
7. source 走现有 9998 push，sink 写 sidecar 并 ACK。
8. source 回 `CookieRefreshOk { cookies, generated_at }`；sink 更新 `meta.json` 的精确 `generatedAt`，再执行 `abx sync`。

不新增 source `/pull` 端口：abx sink 一定有 9998；source `/pull` 需要新端口、新白名单、新调用方身份传播，而 hub 控制面已能做认证与路由。refresh-on-push 只有一条数据路径和一套加密/ACK。

### 2. 协议兼容

- **不升 `NODE_PROTOCOL_VERSION`**，保持 3，只加 `capabilities` 字段和新增消息，避免旧节点直接无法注册。
- `HubInfoOk` 和 `Register` 增加 `#[serde(default)] capabilities: Vec<String>`；旧节点解析为空列表。`CookieRefresh` 的 `sent_at` / `nonce` 也带 `#[serde(default)]`，但新 hub 会拒绝缺失或过期的控制帧；旧 sink 从不发送 pull，因此不受影响。
- 能力名常量：`NODE_CAP_COOKIE_REFRESH = "cookie_refresh_v1"`。
- 不改 `CookieEnvelope` 版本，避免 source 升级后旧 sink 拒收。
- 旧 hub 不声明能力，新 CLI 直接提示升级；旧 source 没有能力，hub 不会发 refresh；旧 sink 仍能接收 v1 push。
- 升级顺序：hub → source → sink（pull 需要 hub/source 新版本；push 不受影响）。

### 3. `abw` 不新增 `--fresh`，只按 TTL 自动补拉

- `--state/--profile node:<uid>` 启动时读 `meta.json.receivedAt`；缺失或超过 `ABX_COOKIE_MAX_AGE_SECS`（默认 120 秒）→ 自动 refresh。
- 自动 refresh 超时 3 秒；失败时 `--strict-cookie-sync` 退出 1，非 strict 警告并使用旧快照。
- sidecar 缺失且 refresh 失败：非 strict 也会因无 state 退出 1。
- 想立即强制刷新：先 `abx cookie pull --node <id>`，再启动 `abw`。
- `ABX_COOKIE_MAX_AGE_SECS=0` 让每次启动都触发自动补拉，但不是新 CLI flag；负数、非数字或溢出值回落默认 120 秒。
- 无 `meta.json` 的旧 sink 视为过期，升级后会触发一次补拉；这是兼容期的保守行为。
- 本机未配置任何 hub 时跳过自动补拉，保持纯离线行为。

### 4. meta 语义

- 普通 push 只写 `receivedAt`、`cookies`；`generatedAt` 清空，因为 push 协议不携带 source 的导出时间。
- pull 完成后由 `CookieRefreshOk.generated_at` 写入精确 `generatedAt`。
- `snapshot_at` 只表示“最近一次 pull 能确认的生成时间”，不伪装成普通 push 的精确值。

## 后果

- sink 可以在 source 在线但 Cookie 未变化时主动拿到快照，也能在 TTL 过期时自动补拉。
- 多一次控制面往返；source 仍按 peer 的 `send_cookie` 授权，pull 不能绕过出站边界。
- source 的 30 秒最小推送间隔不会阻塞 pull：refresh 请求显式绕过节流，但仍复用 export 缓存（`force_all=false`）。
