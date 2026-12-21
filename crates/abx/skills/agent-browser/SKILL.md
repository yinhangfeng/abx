---
name: agent-browser
description: Operate abx node networks (hub/node), Chrome cookie sync, browser automation, and remote Chrome through abw. Use for web tasks (navigate, interact, fill, screenshot, extract, test), reusing Chrome login cookies, driving another node's Chrome, or installing, connecting, approving, and diagnosing abx hub/node machines. 触发词：浏览器自动化、网页操作、登录态/cookie 同步、远程 Chrome、安装 abx、abx init、hub/node 接入、节点审批、abx doctor。
allowed-tools: Bash(abx:*), Bash(abw:*), Bash(npm:*), Bash(ssh:*)
---

# abw + abx

`abx` 把多台机器组成 hub/node 节点网络：Chrome 登录态经 agentcookie 同步到 cookie sink 节点，`abw`（agent-browser 的 wrapper）复用这些登录态，或经节点网络驱动另一台机器的 Chrome。本说明随 CLI 发布，可随时用 `abx skill show` / `abx skill install` 重新获取或覆盖安装；命令全貌看 `abx --help` 与 `abx <command> --help`。执行浏览器动作前先取当前版本的命令参考：`abw skills get core`（更多流程用 `abw skills list`），参考里的 `agent-browser` 命令替换为 `abw`，参数保持不变。

## 接通机器（安装 → hub → node → 审批）

每台机器各自执行一次；若 agent 能访问多台机器（如经 SSH），在每台目标机器的 shell 中分别执行，`abx init` 必须在本机运行。

1. 在每台目标机器安装并确认版本：

   ```bash
   npm install -g abx-cli          # 预发布：npm install -g abx-cli@alpha
   npm install -g agent-browser    # 浏览器任务与 doctor 检查需要
   abx --version && abw --version
   ```

   完成标准：每台机器上 `abx --version` 与 `abw --version` 都输出版本号，两个命令都在 PATH 中。

2. 选一台地址固定的机器作为 hub 并初始化：

   ```bash
   abx init --as hub
   ```

   默认取主机名作节点 id、监听 `0.0.0.0:7940`、自动生成网络 token、cookie 角色为 `sink`，并安装常驻服务（Linux systemd user / macOS LaunchAgent）。需要覆盖时看 `abx init --help`。完成标准：退出码 0；`abx status --json` 的 `node.hasNetworkToken` 为 `true`。

3. 在其余每台机器初始化为 node，并指向 hub：

   ```bash
   abx init --as node --hub <hub-host>:7940
   ```

   默认 macOS node 为 cookie `source`，Linux node 为 `sink`；node 自动生成 `node_key` 并向 hub 申请加入，无需手工复制 token。hub 需放行 TCP 7940（节点默认只监听回环，仍可经 hub 中继访问）。完成标准：退出码 0；`abx status --json` 的 `node.hub` 等于 hub 地址且 `node.hasNodeKey` 为 `true`。

4. 在 hub 上审批新节点：

   ```bash
   abx hub pending
   abx hub approve <node-id>
   abx hub nodes
   ```

   完成标准：`abx hub nodes` 中所有目标节点为 `approved`；节点重连后 `abx status --json` 的 `node.hasNetworkToken` 变为 `true`，对应 cookie 服务自动启用。

5. 验证整网：

   ```bash
   abx doctor
   abx status --json
   ```

   完成标准：`abx doctor` 无 `fail`（无 systemd user bus 的容器/WSL 里 `service` 可能是 `warn`，按提示手工启用服务）；`abx hub nodes` 与各节点 token 状态一致。

## 使用已接通的链路

### 复用 Chrome 登录态

在 cookie sink 节点（默认 hub 或 Linux node）：

1. 确认同步链产出了 state：`abx status --json` 中 `sidecar.exists` 与 `state.exists` 为 `true`，必要时执行 `abx sync --force`。完成标准：`state.count` 大于 0。
2. 用 `abw` 执行浏览器动作：

   ```bash
   SESSION="$(abw session id --scope worktree)"
   abw --session "$SESSION" open https://example.com
   ```

   `abw` 默认刷新 state 并给新浏览器注入 `--state`，`abx watch` 常驻向活跃 managed session 增量注入 cookie；无需登录态时加 `--no-cookie-sync`。完成标准：页面动作成功且登录态生效。需要手动注入时用 `abx inject --session "$SESSION" --no-sync`；批量前先 `abx inject --all-managed --dry-run` 预览目标。

### 驱动另一台节点的 Chrome

1. 在目标节点的 Chrome 打开 `chrome://inspect/#remote-debugging` 并开启「Allow remote debugging」；确认目标节点已 approved（`abx status --json` 的 `node.hasNetworkToken` 为 `true`）。完成标准：目标节点 token 就绪且 Chrome 调试端口可用。
2. 在任意已接入节点执行：

   ```bash
   abw --node <node-id> --session "$SESSION" open https://example.com
   ```

   `abw --node` 自动建立临时转发并展开为 `--cdp <本地端口> --pin-tab`，不注入 cookie state；端口缺省为 `[remote].port` / 9222，其他端口需在目标节点 `[node].allowed_ports` 与 hub 白名单放行。排障可先用 `abx connect --node <node-id> --local 127.0.0.1:9223 --once` 验证隧道。完成标准：页面在目标节点 Chrome 中打开。`--node` session 属于 external，不参与 cookie 增量注入。

## 诊断

先运行 `abx doctor` 与 `abx status --json`，按报告中的 `fail` / `warn` 修复；具体选项以 `abx <command> --help` 为准。

- 节点一直 pending：hub 上执行 `abx hub pending`、`abx hub approve <node-id>`；检查 hub 的 7940 可达与 hub 服务状态；节点再看 `node.hasNetworkToken`。完成标准：`abx hub nodes` 为 `approved` 且节点 token 为 `true`。
- 登录态没同步：核对 source 节点的 `agentcookie-source`、`abx-node` 与 sink 节点的 `agentcookie-sink`、`abx-watch`、`abx-node` 服务；用 `abx sync --force` 重建 state，用 `abx inject --all-managed --dry-run` 查看目标 session。完成标准：sidecar 更新、state 有 cookie、managed session 注入成功。
- 远程 Chrome 不通：确认目标节点已 approved、`abx node` 在运行、Chrome 已开启 remote debugging、端口在 `allowed_ports`；用 `abx connect` 验证隧道。完成标准：`abw --node` 能打开页面。
- 服务异常：Linux 查 `systemctl --user status <unit>` 与 `journalctl --user -u <unit>`；macOS 查 `launchctl print gui/$(id -u)/<label>`；日志在 `~/.abx/` 与 `~/.agentcookie/`。macOS `launchctl bootstrap` 失败时，按 `abx init` 输出给出的手工命令重试。完成标准：相关服务 active / running，`abx doctor` 无 `fail`。

## 边界

- 节点控制与数据连接为明文 TCP，仅用于可信局域网或 WireGuard；不要把 7940 暴露到公网。
- cookie 同步只复制 cookie，不包含 localStorage / IndexedDB / 缓存；DBSC 站点（如 Google）无法仅靠复制 cookie 获得登录态。
- hub 与 Linux node 默认 cookie sink，macOS node 默认 source；`--cookie-sync` / `--cookie-target` 只在需要改变默认拓扑时使用。`shared_secret` 由节点网络 token 自动派生，无需手写 `source.yaml` / `sink.yaml`。
- 每台机器的 `abx init` 必须在本机执行；abx 没有远程初始化另一台机器的命令。`abx init` 安装 `abw` 并把本 skill 覆盖安装到 `~/.agents/skills/<name>/SKILL.md`（默认 `agent-browser`，旧文件备份为 `SKILL.md.bak.<ts>`）。

<!-- managed by abx -->