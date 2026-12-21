# 0011：节点本地密钥自动注册与 hub 审批

- 状态：已接受
- 日期：2026-12-21
- 相关：`docs/adr/0008-v0.2-node-network-hardening.md`、`crates/abx/src/tunnel/enroll.rs`、`crates/abx/src/tunnel/{hub,node}.rs`、`crates/abx/src/init.rs`

## 背景

节点网络原先要求所有机器共享同一个 token：hub 首次 `abx init --as hub` 随机生成后，其他节点需要在每台机器上手工复制 `--token`（或写入 `[node].token`）。用户希望“每台机器只执行一次 `abx init`，节点连上 hub 后即可用”，并且不要再人工分发共享 token。

参考 Syncthing / ZeroTier / Tailscale / Headscale 的常见做法，把身份拆成两层：

- **节点身份**：每个节点本地生成并持有自己的私钥/密钥，不需要用户复制；
- **准入授权**：hub 管理员明确批准新节点；批准后节点自动获得网络凭证，无需手工分发。

## 决策

1. **本地生成 `node_key`**：`abx init --as node` 用 CSPRNG 生成 32 字节随机 `node_key`（64 位 hex）写入 `[node].node_key`（0600 配置，不提供环境变量覆盖）。新节点不再接受 `--token`；旧手工共享 token 模式已完全移除。
2. **新协议消息**：`NodeMessage` 增加 `enroll { node_id, node_key, listen_port, advertise }`、`enroll_pending { node_id }`、`enroll_ok { node_id, token }`、`enroll_rejected { message }`。节点以空 token 启动时先循环发起 `Enroll`（沿用 2s→30s 退避重试），等待审批。
3. **hub 审批注册表**：hub 把申请写入 `<data_dir>/hub-nodes.json`（默认 `~/.local/share/abx/hub-nodes.json`，0600，进程间锁 + 原子写）。只保存 `node_key` 的 SHA-256 摘要，不落盘明文密钥；记录包含 `node_id`、`status`（`pending`/`approved`/`revoked`）、监听端口、最近来源地址与时间。相同 `node_id` 使用不同密钥会被拒绝；同一密钥不能改绑其他 `node_id`；被吊销密钥不能换名重新申请。
4. **hub 管理命令**：
   - `abx hub pending`：列出等待审批节点（id / 地址 / 监听端口 / 申请时间）；
   - `abx hub approve <NODE_ID>`：批准（或重新批准已吊销节点）；
   - `abx hub revoke <NODE_ID>`：吊销节点并轮换网络 token；
   - `abx hub nodes`：查看全部登记节点与状态。
5. **批准后自动拿 token**：节点下一次 `Enroll` 重试时，hub 对 `approved` 记录返回 `enroll_ok { token }`；节点守护进程把 token 原子写回配置 `[node].network_token`（`config::persist_node_token`，保留其他配置/注释）并转入原有 `Register` 流程。后续重启直接使用已保存 token，无需再次审批。
6. **未审批/已吊销拦截**：`Register` 前 hub 查询注册表：未登记节点被拒绝并提示先申请/批准，`pending` 节点提示“尚未获得 hub 管理员批准”，`revoked` 节点拒绝；已建立的控制连接每 5 秒复查注册表，被吊销节点在 5 秒内被断开。即使是已登记但未批准的节点，持有正确共享 token 也不能注册。
7. **吊销轮换 token**：`abx hub revoke` 在吊销记录后调用 `config::rotate_node_token` 重新生成 32 字节随机共享 token 写回 hub 配置。运行中的 hub 每次鉴权读取配置中的最新 token；检测到 token 轮换后 5 秒内断开所有旧会话。其他已批准节点用旧 token `Register` 收到“token 无效”时，清空本地 token 并用 `node_key` 立即重新 `Enroll`，自动获得并保存新 token；被吊销节点 `Enroll` 被拒绝并停留在离线状态。
8. **状态/诊断/文档**：`abx status` 增加 `hasNodeKey`，`abx doctor` 接受 `node_key` 作为有效凭据并提示等待审批语义；`abx init --as hub` 的加入提示改为 `abx init --as node --hub <HOST:PORT>` + `abx hub approve <节点id>`；README / DESIGN / PRD 同步更新。后续 ADR 0012 进一步移除了旧手工 token 兼容与旧 `abx remote` / `abx relay`。

## 备选方案与放弃原因

- **继续人工复制共享 token / SSH 自动带过去**：用户明确认为麻烦；共享 token 无法表达“哪台机器被批准/吊销”。
- **一次性邀请码 / 短码配对**：仍需要用户手工传递短码，且短码需要额外过期/单次使用状态。
- **完整 Ed25519 challenge-response / mTLS**：安全模型更彻底，但会改动所有数据面连接、证书/密钥管理与协议兼容，当前阶段改动面过大；先用本地密钥登记 + hub 审批 + 共享 token 轮换解决核心痛点，后续可在数据面上升级到每节点密钥。
- **首次连接 TOFU 自动信任**：无需人工审批，但任何能访问 hub 端口的机器都会被自动信任；保留显式 `approve` 作为默认安全边界。

## 后果

- 正面：新节点只需一次 `abx init --as node --hub <hub>`，无需在任何机器上手工复制 token；hub 端可查看/批准/吊销节点；吊销会自动轮换 token 并让其他已批准节点无感重新获取。
- 负面 / 限制：节点密钥与审批流程仍运行在明文 TCP 协议上，仅适合可信局域网或 WireGuard；`node_key` 在 `Enroll` 时随协议传输，当前未做独立挑战签名；数据面节点直连仍使用审批后下发的共享网络 token，而非每节点独立数据面凭证；旧 `abx remote` / `abx relay` 与 cookie 独立角色已在 ADR 0012 移除/统一。