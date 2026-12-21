---
name: agent-browser
description: Browser automation and abx node-network operations through abw. Use for web tasks (navigate, interact, fill, screenshot, extract, test), reusing Chrome login cookies, driving Chrome on another node, or setting up, connecting, and diagnosing abx hub/node machines. 触发词：浏览器自动化、网页操作、登录态/cookie 同步、远程 Chrome、abx init/hub/node。
allowed-tools: Bash(abw:*), Bash(abx:*)
---

# abw + abx

`abw` 是 agent-browser 的 wrapper：默认刷新 Chrome 登录 cookie state 并注入新浏览器 session，也可以通过 `abx` 节点网络连接其他机器的 Chrome。浏览器任务统一使用 `abw`。若 `abx` / `abw` 尚未安装，先执行 `npm install -g agent-browser abx-cli`（预发布用 `abx-cli@alpha`），再验证 `abx --version && abw --version`；其他安装方式见仓库 README。说明随 CLI 发布，可随时用 `abx skill show` 重新获取。

## 开始前：读取浏览器命令参考

执行浏览器任务前，先取当前版本 agent-browser 的完整命令参考：

```bash
abw skills get core
```

参考中的 `agent-browser` 命令一律替换为 `abw`，参数保持不变；更多专门流程用 `abw skills list`，wrapper 自有参数（`--node`、`--remote`、`--no-cookie-sync`、`--strict-cookie-sync`）用 `abw --help`。完成标准：已读取参考并确定本次要用的 `abw` 命令。

## 工作流 1：执行浏览器任务

1. 为当前 worktree / 任务固定一个 session id：

   ```bash
   SESSION="$(abw session id --scope worktree)"
   ```

   完成标准：`$SESSION` 非空。该任务后续每条浏览器命令都带 `--session "$SESSION"`。

2. 按任务需要选择启动方式：

   | 需要 | 命令前缀 | session 行为 |
   | --- | --- | --- |
   | 复用当前用户的 Chrome 登录态 | `abw --session "$SESSION"` | `managed`：刷新 state、注入 `--state`，支持运行中增量注入 |
   | 不需要登录态（公开页面、测试账号、一次性验证） | `abw --no-cookie-sync --session "$SESSION"` | `managed`，关闭 cookie 同步；也可用 `ABX_NO_COOKIE_SYNC=1` |
   | 另一台节点的 Chrome | `abw --node <node-id[:port]>` | `external`：建立本地转发并展开为 `--cdp <本地端口> --pin-tab`，不注入 state |
   | 调用方自己管理的 CDP 或 state | `abw --cdp <url> --session "$SESSION"` / `abw --state <file> --session "$SESSION"` | `external` / `disabled`：abw 保留调用方端点或 state |
   | 本机 9222 端口的 Chrome | `abw --remote --session "$SESSION"` | `external`：展开为 `--cdp <remote.port> --pin-tab` |

   `--strict-cookie-sync` 在 state 刷新失败时直接退出；默认仅告警并继续。完成标准：已按上表选定模式。

3. 用 `abw` 执行动作：

   ```bash
   abw --session "$SESSION" open https://example.com
   abw --session "$SESSION" snapshot -i
   ```

   完成标准：请求的页面动作成功（或得到可判定的业务结果），输出反映预期页面/登录态。登录态缺失时转到「诊断」。

连接远端 Chrome 前，先在目标节点完成「工作流 2」的接入，并在目标 Chrome 打开 `chrome://inspect/#remote-debugging` 开启「Allow remote debugging」，然后执行：

```bash
abw --node <node-id> --session "$SESSION" open https://example.com
```

完成标准：页面在目标节点的 Chrome 中打开。目标端口缺省为 `[remote].port` / 9222；其他端口需在目标节点 `[node].allowed_ports` 与 hub 白名单中放行。

## 工作流 2：连接新机器（hub / node）

一台有固定地址的机器作为 hub，其余机器作为 node 加入。每台机器执行一次 `abx init`；它负责写配置、安装并启动 systemd user unit（Linux）或 LaunchAgent（macOS）常驻服务。完成标准：命令退出码 0，后续用 `abx status` / `abx doctor` 验证。

1. 在固定地址机器初始化 hub：

   ```bash
   abx init --as hub
   ```

   默认：id 取主机名、监听 `0.0.0.0:7940`、cookie 角色 `sink`。需要覆盖时看 `abx init --help`（`--id`、`--listen`、`--advertise` 等）。完成标准：退出码 0；`abx status --json` 的 `node.hasNetworkToken` 为 `true`。

2. 在其余机器初始化 node：

   ```bash
   abx init --as node --hub <hub-host>:7940
   ```

   默认：macOS node 为 cookie `source`，Linux node 为 cookie `sink`；node 本地生成 `node_key` 并等待 hub 审批。hub 需放行 TCP 7940（协议为明文，仅在可信局域网或 WireGuard 内使用）。完成标准：退出码 0，`abx status --json` 显示已配置 `[node].hub`；未审批的新节点 `node.hasNetworkToken` 为 `false`（已审批的节点直接为 `true`）。

3. 在 hub 上审批节点：

   ```bash
   abx hub pending
   abx hub approve <node-id>
   abx hub nodes
   ```

   完成标准：`abx hub nodes` 中目标节点为 `approved`；节点下次重连自动获取 network token 与派生的 cookie `shared_secret`。在节点上等待并确认 `abx status --json` 的 `node.hasNetworkToken` 变为 `true`（重连通常数秒内完成）。

4. 验证接入：

   ```bash
   abx doctor
   abx status --json
   ```

   完成标准：`abx doctor` 无 `fail`；`abx hub nodes` 中目标节点为 `approved` 且节点 `node.hasNetworkToken` 为 `true`。目标 Chrome 开启 remote debugging 后，`abw --node <node-id> open <url>` 能打开页面。

参考：

- hub 默认监听 `0.0.0.0:7940`，node 默认监听 `127.0.0.1:7940`；node 不开放端口时仍可经 hub 中继访问。跨机直连需在 node 显式设置 `--listen 0.0.0.0:7940`（或 `--advertise`）。
- cookie 角色和转发目标可用 `abx init` 的 `--cookie-sync` / `--cookie-target` 覆盖；cookie 配置与 `shared_secret` 由 abx 管理，无需手工编辑 `source.yaml` / `sink.yaml` 的 `sink.url`、`listen.addr` 或 `shared_secret`。
- `abx init` 安装并启动对应的 `abx hub` / `abx node` / `abx watch` 常驻服务（node 的 cookie 服务在审批后启动）；需要前台调试时再直接运行对应命令。

## 诊断

先运行 `abx doctor` 和 `abx status --json`，按报告里的 `fail` / `warn` 处理；命令详情以 `abx --help` / `abx <command> --help` 为准。

- 登录态没同步：确认 `abx status --json` 的 `state.exists` / `state.modifiedAt` 与 `doctor` 的 `sidecar`、`service`、`state` 检查；运行 `abx sync --force` 重建 state；对活跃 session 手动注入 `abx inject --session "$SESSION"`（或 `--all-managed`，先用 `--dry-run` 预览）。完成标准：`abx inject` 报告注入成功（或 `--dry-run` 列出目标 managed session），刷新页面后登录态生效。
- 节点一直 pending：在 hub 执行 `abx hub pending` 后 `abx hub approve <node-id>`；检查 hub TCP 7940 可达、`abx-hub` 服务运行；在节点运行 `abx status --json` 看 `node.hasNetworkToken`。完成标准：`abx hub nodes` 为 `approved` 且节点 token 为 `true`。
- 远程 Chrome 不可用：确认目标节点 token 已配置、目标 Chrome 已开启 remote debugging、端口在允许列表；可临时在另一个终端运行 `abx connect --node <node-id> --local 127.0.0.1:9222` 手工验证端口转发。完成标准：`abw --node <node-id> open <url>` 能打开页面。
- 服务异常：按 `abx doctor` 输出里的 unit / label 定位；Linux 用 `systemctl --user status <unit>` 与 `journalctl --user -u <unit>`，macOS 用 `launchctl print gui/$(id -u)/<label>`，日志在 `~/.abx/` 与 `~/.agentcookie/`。macOS 若 `launchctl bootstrap` 失败，按 `abx init` 输出给出的手工命令重试后跑 `abx doctor`。完成标准：相关服务为 active / running，`abx doctor` 无 `fail`。

## 边界

- `abw` 只同步 cookie：不包含 localStorage / IndexedDB / 缓存；`--state` 只在浏览器启动时加载，运行中依赖 `abx watch` 向活跃 managed session 增量注入 cookie。
- DBSC（设备绑定会话凭据）站点（如 Google）无法仅靠复制 cookie 获得登录态。
- 节点网络控制与数据连接为明文 TCP，仅用于可信局域网或 WireGuard；不要把 7940 暴露到公网。

<!-- managed by abx -->