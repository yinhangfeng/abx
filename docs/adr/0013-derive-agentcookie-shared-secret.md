# 0013：由节点网络 token 自动派生 agentcookie shared_secret

- 状态：已被 [0016](0016-native-cookie-sync.md) 取代
- 日期：2026-12-21
- 相关：`docs/adr/0012-unified-node-network-cookie-remote.md`、`crates/abx/src/{templates.rs,cookie_sync.rs,init.rs}`

## 背景

ADR 0012 统一了 cookie 转发路径，但仍保留用户已有的 `security.shared_secret`，新机器需要手工在 source/sink 两侧复制同一个 >=32 字节密钥（或使用 agentcookie 原生配对并传递一次性配对码）。这与“各机器一次 `abx init` + hub 审批即可使用、不手工分发密钥”的目标不一致，也让新生成的 `sink.yaml` 缺少 `shared_secret` 而无法通过 agentcookie v1.11 的配置校验。

## 决策

1. 由节点网络共享 `network_token` 经域分离 SHA-256 派生 64 位 hex：`SHA-256("abx-agentcookie-shared-secret-v1\0" || network_token)`，同时写入 source/sink 的 `security.shared_secret`（agentcookie v1.11 支持该兼容路径，要求 >=32 字节）。
2. `abx init` 在已知 token（hub 或已有 token 的节点）时直接写入派生值并启用 cookie 服务；新节点 init 时 token 为空，YAML 先写空占位，cookie 服务单元/plist 只写入并停止/卸载可能残留的旧 cookie 服务、不启用/启动（避免审批前因空密钥反复失败重启），提示等待审批。
3. 节点在审批通过保存 `network_token` 后、节点/hub 启动时，以及 `abx hub revoke` 轮换 token 后，调用 `cookie_sync::refresh_cookie_sync_for_token`：更新对应 YAML（先备份 `*.bak.<ts>`），并启用+重启/重新加载 `agentcookie-source` / `agentcookie-sink` 服务使配置生效。配置未变化时不重启服务。
4. 不再要求用户手工复制 `shared_secret` 或执行 agentcookie 配对；若用户自行配置 agentcookie 原生 `peer.hostname` + keys，本方案仍会写入 `security.shared_secret`，两者可并存（agentcookie 优先使用配对密钥）。

## 后果

- 正面：各机器无需手工处理 `shared_secret`，审批通过后 cookie source/sink 凭据自动一致；token 轮换时自动 re-key 并重启对应服务。
- 负面 / 限制：同一节点网络内所有 approved 节点都知道派生密钥（与当前所有节点共享 network_token 的信任模型一致）；agentcookie v1.11 的 `shared_secret` 属于兼容路径，若后续版本移除该路径，需要改为自动化原生配对。
