---
name: abx
description: Set up and operate abx node networks (hub/node), Chrome cookie sync, and remote Chrome through abw. Use when installing abx on local or remote machines, initializing or approving hub/node membership, syncing Chrome login cookies to another machine, driving another node's Chrome, or diagnosing abx services, node, or cookie failures. 触发词：安装 abx、abx init、hub/node 接入、节点审批、cookie 同步、远程 Chrome、abx doctor。
allowed-tools: Bash(abx:*), Bash(abw:*), Bash(npm:*), Bash(ssh:*)
---

# abx

`abx` 把多台机器组成 hub/node 节点网络：Chrome 登录态由 source 节点的 agentcookie 在本机导出，快照由 abx 经节点网络加密推送到 cookie sink 节点，`abw`（agent-browser 的 wrapper）复用这些登录态，或经节点网络驱动另一台机器的 Chrome。本说明随 CLI 发布，可随时用 `abx skill show` 重新获取；命令全貌看 `abx --help` 与 `abx <command> --help`。浏览器动作的命令参考用 `abw skills get core` / `abw skills list` 动态获取，由 `abw` 的改版 agent-browser skill 提供。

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

3. 在其余每台机器本地初始化为 node（默认角色，不需要 `--hub`），再单独连接一个或多个 hub：

   ```bash
   abx init --as node
   abx node hub add <hub-name> <hub-host>:7940   # 例如 win11 10.66.0.5:7940；可重复执行连接多个 hub
   ```

   默认 macOS node 为 cookie `source`（仅确保本机 agentcookie 与 blocklist），Linux node 为 `sink`（由 abx node 内置监听 `127.0.0.1:9998` 并装 `abx watch`）；`abx init` 自动生成 `node_key` 并安装服务。每添加一个 hub，`abx node hub add` 会自动创建一个指向该 hub 自身的 cookie 目标（默认开启，可关闭）；node 自动向各 hub 申请加入，无需手工复制 token 或 `shared_secret`。hub 需放行 TCP 7940（节点默认只监听回环，仍可经 hub 中继访问）。完成标准：退出码 0；`abx node hub list` 中 hub 地址正确，`abx status --json` 的 `node.hasNodeKey` 为 `true`。

4. 在 hub 上审批新节点：

   ```bash
   abx hub pending
   abx hub approve <node-id>
   abx hub nodes
   ```

   完成标准：`abx hub nodes` 中所有目标节点为 `approved`；节点重连后 `abx status --json` 的 `node.hubs[].hasNetworkToken` 变为 `true`，source 会在下一轮检测到 Chrome cookie 后自动推送。

   如需把 cookie 同步给其他节点（任意节点之间都可同步，由 source 节点决定目标）：

   ```bash
   abx node cookie list
   abx node cookie add <target-name> <hub-name>/<node-id>   # 目标节点需 cookie_sync=sink 且经该 hub 接入
   abx node cookie off <target-name> | on <target-name> | remove <target-name>
   abx node hub cookie <hub-name> off|on                      # 快捷开关该 hub 自身这个默认目标
   ```

   完成标准：`abx node cookie list` 中目标 `enabled=true`（或按需关闭）；目标节点 `cookie_sync=sink` 且已通过所属 hub 审批，source 的 `abx-node` 会自动经节点网络推送快照（不创建任何 agentcookie source/sink 服务或 `source.yaml`）。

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

   多个 source 推同一 sink 时，首个成功推送的 source 为默认（记录在 `~/.agentcookie/sources/default`），其他 source 的快照独立保存在 `~/.agentcookie/sources/<source_id>/cookies-plain.db`。使用非默认 source：

   ```bash
   abw --cookie-source <source-id> --session "$SESSION" open https://example.com
   abx sync --source <source-id> --force
   abx watch --source <source-id>       # 非默认 source 的实时注入需单独启动 watcher
   abx inject --all-managed --source <source-id> --dry-run
   ```

   也可用环境变量 `ABX_COOKIE_SOURCE=<source-id>`；非默认 source 的 state 位于 `~/.cache/abx/states/<source-id>.json`。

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
- 登录态没同步：核对 source 与 sink 的 `abx-node`（或 hub 的 `abx-hub`）与 sink 的 `abx-watch` 服务状态，确认 source 本机 agentcookie 可执行（`abx agentcookie version`）；用 `abx status --json` 查看 `defaultCookieSource`、`cookieSources` 与 `node.cookieTargets`，用 `abx node hub list` / `abx node cookie list` 确认 hub token 已就绪、目标已启用；用 `abx sync --force` 重建 state，用 `abx inject --all-managed --dry-run` 查看目标 session（检查是否 `other-source`）。完成标准：`~/.agentcookie/sources/<source_id>/cookies-plain.db` 更新、state 有 cookie、managed session 注入成功。
- 远程 Chrome 不通：确认目标节点已 approved、`abx node` 在运行、Chrome 已开启 remote debugging、端口在 `allowed_ports`；用 `abx connect` 验证隧道。完成标准：`abw --node` 能打开页面。
- 服务异常：Linux 查 `systemctl --user status <unit>` 与 `journalctl --user -u <unit>`；macOS 查 `launchctl print gui/$(id -u)/<label>`；日志在 `~/.abx/`。macOS `launchctl bootstrap` 失败时，按 `abx init` 输出给出的手工命令重试。完成标准：相关服务 active / running，`abx doctor` 无 `fail`。

## 边界

- 节点控制与数据连接为明文 TCP，仅用于可信局域网或 WireGuard / Tailscale / SSH 隧道；不要把 7940 暴露到公网。信任模型为“审批即信任”（ADR 0017）：已批准节点互相信任，不做逐节点 ACL；不要将 hub 共享给互不信任的节点。
- cookie 同步只复制 cookie，不包含 localStorage / IndexedDB / 缓存；DBSC 站点（如 Google）无法仅靠复制 cookie 获得登录态。
- hub 与 Linux node 默认 cookie sink，macOS node 默认 source；`--cookie-sync` 只在需要改变默认角色时使用。source 节点通过 `abx node cookie ...` 决定同步到哪些目标节点（默认每个已添加的 hub 自身开启）；目标节点需为 `cookie_sync = "sink"`（hub 或 Linux node）且与 source 经同一 hub 接入。快照由 abx 用节点网络 token 在应用层加密并认证，sink 接受自身配置的所有 hub token；不存在 `shared_secret`、`source.yaml` 或 `sink.yaml`。不同 hub 下相同节点 id 在 sink 会共用 source 目录，建议节点 id 全网唯一；非默认 source 的实时注入需单独运行 `abx watch --source <source-id>`。
- 每台机器的 `abx init` 必须在本机执行；abx 没有远程初始化另一台机器的命令。`abx init` 安装 `abw`，并把改版 agent-browser skill 覆盖安装到 `~/.agents/skills/agent-browser/SKILL.md`；`abx` 自身 skill 只通过 `abx skill show` 读取，不安装到全局。

<!-- managed by abx -->