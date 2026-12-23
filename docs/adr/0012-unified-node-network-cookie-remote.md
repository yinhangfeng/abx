# 0012：节点网络统一承载 cookie 同步与远程 Chrome，移除旧兼容路径

- 状态：已接受
- 日期：2026-12-21
- 后续变更：`abw` 的 `--node` 入口已改为 `--cdp node://...`，`--remote` 已移除；详见 [ADR 0026](0026-abw-cdp-node-scheme.md)。
- 相关：`docs/adr/0008-v0.2-node-network-hardening.md`、`docs/adr/0011-node-key-enrollment.md`、`crates/abx/src/{init.rs,templates.rs,tunnel/}`

## 背景

项目处于早期开发阶段。v0.1 遗留了独立 cookie 角色（`source`/`sink`/`sink-only`/`runner`）、`abx relay` TCP 转发、`abx remote` SSH 反向隧道与 `remote setup`，以及手工共享 token（`--token` / `ABX_NODE_TOKEN` / `ABX_NODE_KEY`）。在引入节点网络与 hub 审批入网后，这些路径与“每台机器一次 `abx init`，连上 hub 即可用，统一承载 cookie 同步与远程 Chrome”的目标冲突，也增加配置与文档负担。

## 决策

1. **不保留兼容**：直接删除 `crates/abx/src/remote.rs`、`crates/abx/src/relay.rs`，CLI 移除 `abx remote`、`abx relay`、`init` 的独立角色与 `--sink-url`，全部命令与环境变量移除 `--token` / `ABX_NODE_TOKEN` / `ABX_NODE_KEY` / `ABX_REMOTE_HOST` / `ABX_RELAY_*`。
2. **`abx init` 仅两个角色** `hub|node`，同时按平台自动配置 cookie 同步：
   - `hub` 与 Linux `node` 默认 `cookie_sync="sink"`：写/合并 `sink.yaml`（强制 `listen.addr=127.0.0.1:9998`、`live_cdp.enabled=false`、`skip_chrome_sqlite=true`，其他用户字段保留，改动前备份），安装 `agentcookie-sink` + `abx-watch`；
   - macOS `node` 默认 `cookie_sync="source"`：改写 `source.yaml` 的 `sink.url=http://127.0.0.1:9999`（保留其他字段，改动前备份），安装 `agentcookie-source` + `abx-node`；
   - `--cookie-sync off|source|sink` 可覆盖，`--cookie-target <node-id>` 指定 source 目标，缺省 `hub` 作为 hub 自身别名。
3. **cookie 转发内置到 `abx node`**：source 节点在本地 `127.0.0.1:9999` 启动转发器，复用节点网络客户端与共享 token 状态（轮换后新连接自动使用新 token）连接目标 sink 的 `9998`。sink 节点的有效端口白名单自动包含 9998（除 `remote.port` 与 `allowed_ports` 外）。
4. **远程 Chrome 统一使用节点网络**：保留 `abx connect --node <id>` 与 `abw --node <id[:port]>`；`abw --remote [port]` 仅保留“连本机 Chrome 调试端口”语义，不再有跨机 SSH 隧道。`abx status` / `doctor` 移除 remote 检查，node 状态改为 `has_network_token` / `has_node_key` / `cookie_sync` / `cookie_target`。
5. **注册表强约束**：只有 hub 注册表中 `approved` 的节点可 `Register`；未登记节点即使持有正确共享 token 也拒绝（`enroll::registration_allowed` 明确报错），彻底去掉“旧共享 token 兼容”。

## 后果

- 正面：用户只需在各机器各执行一次 `abx init`（node 指定 `--hub`），hub 审批即可；cookie 同步与远程 Chrome 共用一条节点网络，不需要公网暴露 9999、不再需要 SSH 反向隧道或单独配置 relay；无历史兼容分支。
- 负面 / 限制：从旧版本升级需要重新执行 `abx init` 并清理旧服务（`abx uninstall` 会清理带标记的旧单元/plist）；`shared_secret` 随后由 ADR 0013 改为自动派生，无需手工配置；节点协议仍为明文 TCP，适用于可信局域网 / WireGuard。
