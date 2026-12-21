# abx 产品需求文档（PRD）

- 状态：已实现（v0.1，M0–M6 完成；v0.2 节点网络与安全加固完成；实现契约与差异见 [docs/DESIGN.md](DESIGN.md)）
- 日期：2026-12-18
- 仓库：https://github.com/yinhangfeng/abx
- 主命令：`abx`；agent-browser wrapper 命令：`abw`

## 1. 背景与问题

AI agent 越来越多地运行在远端 Linux 机器（开发机、云主机、CI、沙箱）上，用浏览器完成需要登录态的任务；但用户的真实登录态在本地 Mac 的 Chrome 里。

现状的缺口：

1. **`agent-browser` 的 session 模型与 cookie 同步工具不匹配**
   - `agent-browser` 每个 session（例如每个 worktree 一个）启动一个独立的 Chrome 实例，各自使用随机 CDP 端口。
   - `agentcookie` 官方只支持「单个固定调试端口的 Chrome」：Linux sink 通过 CDP 向 `--remote-debugging-port` 的 Chrome 及其 browser context 注入；或 `agentcookie agent-sync` 在 Mac 上拉起一个专用 Chrome（固定端口）让 agent-browser `--cdp` 连过来。
   - 后者意味着所有 agent 共用同一个浏览器/profile，互相干扰；前者需要常驻 Chrome，也不符合「不需要时常驻」的偏好。
2. **`agent-browser --state` 只在浏览器首次启动时加载**
   - 已经运行中的 session 不会感知 Mac 上 Chrome 新登录/刷新的 cookie，需要增量注入。
3. **多工具配合、安装配置门槛高**
   - agentcookie 是 Go 二进制（无 npm 包），需要手动下载、配对、写配置、装 LaunchAgent/systemd；
   - 远端还要单独装 relay、watcher、agent-browser。
4. **需要控制注入的范围与时机**
   - 不能把所有活跃浏览器都无脑写入 Mac 的 cookie：测试账号 session、公开浏览 session、通过 `--cdp` 连外部 Chrome 的 session 都不应被注入。

## 2. 产品定位

**`abx` 是 agent 浏览器登录态工具包（Agent Browser eXtension Kit）**：一个 Rust 编写的单二进制 CLI，把
`agentcookie`（Chrome 登录态来源）与 `agent-browser`（agent 浏览器）组合起来，并把部署、同步、注入、远程调试隧道、skill 安装收敛到一个入口。

- 对外只主推一个仓库、一个主命令 `abx`，外加一个轻量的 `abw`（agent-browser wrapper）。
- 内部组件策略：**不 fork** `agent-browser` / `agentcookie`；`agentcookie` 由 `abx` 管理下载与调用；`agent-browser` 作为可选外部依赖由 `abw` 解析调用。
- 面向未来：cookie 来源（`CookieSource`）、session 发现（`SessionDiscoverer`）、浏览器后端都可替换；`state.json` 采用 Playwright `storageState` 兼容格式。

## 3. 目标与非目标

### 3.1 目标

- G1：Mac Chrome 登录后，远端 agent-browser 新建 session 自动带上 cookie（默认开启，可关）。
- G2：运行中的 managed session 在 Mac cookie 变化后自动增量重注入（watch），且只注入被允许的 session。
- G3：可以按需手动注入（指定 session 或任意 CDP 端点），并提供 dry-run 可观测。
- G4：`abx` 一条命令完成本机/远端初始化：安装并托管 agentcookie、配置 LaunchAgent / systemd、安装 skill。
- G5：`abx remote up/status/down` 维护 Mac → 远端的 Chrome 调试端口反向隧道，远端 `abw --remote` 可直接用 Mac Chrome。
- G6：单二进制分发、跨平台（macOS arm64、Linux x64 优先），安装流程可重复执行（幂等）、可卸载。

### 3.2 非目标（v1）

- 不同步 localStorage / IndexedDB / Service Worker（只同步 cookie；数据库类登录态如 DBSC 绑定会话不保证）。
- 不做网页自动化能力本身（完全委托 agent-browser）。
- 不 fork、不内嵌修改 agent-browser / agentcookie 源码。
- 不提供云端托管服务、不发送任何遥测。
- 不支持非 Chromium（Firefox/WebKit）的浏览器注入。
- 不做多用户/团队共享 cookie 的权限治理（假设单机单用户）。

## 4. 用户与典型场景

1. **单机远端开发机（如 n37）**：Mac 上 agentcookie source 监听 Chrome cookie 变化；远端跑 `abx relay` + agentcookie sink + `abx watch`；agent 在任意 worktree 里用 `abw --session <id> open <url>`，直接已登录。
2. **多 worktree 并行 agent**：每个 worktree 用 `agent-browser session id --scope worktree` 得到独立 session id；互不干扰，各自有独立 Chrome。
3. **干净环境/测试账号**：`abw --no-cookie-sync ...` 启动的 session 不带 Mac cookie，也不会被 watcher 注入。
4. **用 Mac 上已登录的 Chrome**：Mac 上 `abx remote up`，远端 `abw --remote open <url>`（展开为 `--cdp 9222 --pin-tab`）。
5. **其他工具/自定义脚本**：`abx sync` 生成 `state.json` 供任意支持 Playwright storageState 的工具使用；`abx inject --cdp <url>` 给任意 CDP 端点注入。

## 5. 术语

| 术语 | 含义 |
| --- | --- |
| source | Mac 上半透明的 agentcookie source 进程（`agentcookie source --watch --skip-local-storage`） |
| sink | 远端（或本机）的 agentcookie sink 进程，写 sidecar sqlite |
| sidecar | `~/.agentcookie/cookies-plain.db`，明文 cookie SQLite |
| state | `~/.cache/abx/state.json`，Playwright storageState 兼容 JSON |
| managed session | 通过 `abw` 启动且未被 `--no-cookie-sync` 关闭同步的 agent-browser session |
| external session | `--cdp` / `--auto-connect` / `--remote` 连接外部浏览器的 session，永不注入 |
| relay | TCP 端口转发（远端对外 IP:9999 → agentcookie sink 127.0.0.1:9998） |
| remote tunnel | Mac 上 `ssh -R` 把本机 Chrome 调试端口反向转发到远端 |

## 6. 功能需求

### F1 初始化与部署

- `abx init`（本机，按 OS 自动识别角色）：
  - macOS：安装/校验托管的 agentcookie 二进制；生成 agentcookie `source.yaml`（含 sink URL、`--skip-local-storage`）；安装 LaunchAgent（`com.yinhangfeng.agentcookie-source` 风格，带 abx 标记）；提示检查 Chrome DB 路径；安装 `abw`（若未在 PATH）；安装 skill。
  - Linux：安装/校验托管的 agentcookie 二进制；生成 `sink.yaml`（`live_cdp.enabled: false`、`skip_chrome_sqlite: true`）；生成并启用 systemd user 单元：`agentcookie-sink.service`、`abx-relay.service`、`abx-watch.service`。
  - 所有改动幂等，带标记；`abx init --dry-run` 展示将要执行的动作；`abx uninstall` 可全部撤销。
- `abx init --as source|sink|sink-only|runner`：显式指定角色。
- `abx remote setup <ssh-host>`：通过 SSH 在远端一键初始化 sink 侧：
  - 先检查远端可用性；如果远端缺少安装 `abx` 所需条件（无 curl/tar 等）或缺少 `node>=22`/`npm` 且需要安装 `agent-browser`，**直接报错并说明原因**，不做静默降级。
  - 安装 `abx`：使用官方发布二进制（GitHub Releases，校验 sha256）或包管理器；**不通过 SCP 复制本地文件**（是否允许例外见开放问题）。
  - 执行 `abx init --as sink`；输出远端连接说明（Mac 上需要写的 sink URL / 隧道命令）。
  - `abx remote uninstall <ssh-host>`。

### F2 agentcookie 包装

- `abx agentcookie <args...>`：透传给托管的 agentcookie 二进制（不改写参数）。
- 二进制管理：
  - 存放于 `~/.local/share/abx/bin/agentcookie-<version>`（或 `%LOCALAPPDATA%`）。
  - 版本固定（PRD v1 目标 `v1.11.x` 或更新稳定版，以实际 API 为准），从 GitHub Releases 下载，校验 sha256；macOS 额外用 `codesign --verify` 校验签名。
  - `abx agentcookie` 找不到二进制时给出明确安装提示（`abx init` 或 `abx upgrade-agentcookie`）。
  - 不覆盖系统 PATH 中用户自行安装的 `agentcookie`；提供的 shim 可选。

### F3 `abw`（agent-browser wrapper）

**解析真实 agent-browser**
- 顺序：`ABX_AGENT_BROWSER` 环境变量 → abx 配置文件 `agent_browser_path` → PATH 中 `agent-browser` → 报错（附安装指引）。
- `abw --version` / `abw --help` 正常透传，不注入扩展参数。
- 不内置 agent-browser 二进制（可选依赖）。

**参数约定**

| 参数 | 行为 |
| --- | --- |
| 默认 | 先 `abx sync`（必要时），然后给 agent-browser 注入 `--state <statePath>` |
| `--no-cookie-sync` / `ABX_NO_COOKIE_SYNC=1` | 不刷新 state、不注入 `--state`，并记录该 session 为 disabled（watcher 不碰） |
| 用户已显式传 `--state` 或设置 `AGENT_BROWSER_STATE` | 不覆盖 |
| `--cdp <v>` / `--auto-connect` | 跳过 state 注入与刷新，记录为 external |
| `--remote [port]` | 展开为 `--cdp <port> --pin-tab`（默认端口 9222 或 `ABX_REMOTE_PORT`）；不注入 state；记录为 external |
| `--node <ID[:PORT]>` | 经 abx 节点网络连接远端节点 Chrome：本地起临时转发器，再展开为 `--cdp <本地端口> --pin-tab`（不注入 state；与 `--remote`/`--cdp`/`--auto-connect`/`--pin-tab` 互斥，冲突退出码 2） |
| `--` | 强制后续参数透传给 agent-browser |

- 退出码原样透传；找不到 agent-browser 返回 127；同步 state 失败只警告不阻断（除非 `--strict-cookie-sync`）。
- 可执行路径解析必须避免递归调用自身（若 PATH 中的 `agent-browser` 指向 shim，需要检测并跳过）。

**session 注册表**（`~/.cache/abx/sessions.json`，0600）

- 每次 `abw` 调用（非 `--help`/`--version` 等纯信息命令）记录/更新当前 session 名：
  - `cookieSync: true|false`
  - `kind: managed|external`
  - 最近活动时间
- session 名解析：`--session <name>` > `AGENT_BROWSER_SESSION` > 默认（agent-browser 的默认 session 名）；若无法确定则只做 state 注入，不做注册。
- 同名 session 后续用 `--no-cookie-sync` 启动时覆盖为 disabled；`abw --no-cookie-sync` 对已存在且活跃的 session 不执行注入。
- watcher 周期清理已不活跃的注册项。

### F4 state 生成（`abx sync`）

- 命令：`abx sync [--force] [--json]`。
- 输入：sidecar sqlite（默认 `~/.agentcookie/cookies-plain.db`；可用 `--sidecar-db` / `ABX_SIDECAR_DB` 覆盖）。
  - `expires_utc` / `last_access_utc` 以 64 位整数读取（Chrome 1601 纪元微秒）。
  - 跳过：空 name/host、value 以 `agc1:` 开头的 sealed cookie、已过期、`has_expires=1` 但时间戳无法解析。
  - 映射：`has_expires=1` 或 `is_persistent=1` → 换算 Unix 秒；否则 `expires=-1`、`session=true`。
  - SameSite：-1 不写字段；0/1/2 → `None`/`Lax`/`Strict`；`None` 且非 Secure → 降级 `Lax`。
  - 排序按 `last_access_utc` 升序，超过 `MAX_COOKIES=3000` 丢弃最久未用的。
  - 可选域过滤：配置 `domain_allowlist` / `domain_blocklist`（支持 `.example.com` 与精确 host，后缀匹配，通配 `%.example.com`）。
- 输出：`{ "cookies": [...], "origins": [] }`，字段与 Playwright storageState 兼容（额外 `size`、`session` 字段无害）。
- 写入：临时文件 + rename；目录 0700、文件 0600；仅当 sidecar mtime 大于 state mtime（或 state 不存在 / `--force`）时重建。
- `--json` 输出 `{ ok, data: { statePath, sidecarDb, rebuilt, stats } }`。

### F5 watcher（`abx watch`）

- 命令：`abx watch [--interval <ms>] [--dry-run] [--json]`，默认间隔 5000ms。
- 每轮：
  1. 若 sidecar mtime 变化（或首轮/重启），触发 `sync`（若 state 需重建）；若无变化且非首轮，跳过。
  2. 读取 session 注册表；仅处理 `cookieSync=true && kind=managed` 的 session。
  3. 通过 `agent-browser session list --json` 取活跃 session 交集；不活跃的注册项清理。
  4. 对每个活跃 managed session，执行 `agent-browser --session <name> --json get cdp-url` 得到 WebSocket URL。
  5. 通过浏览器级 CDP WebSocket 发送 `Storage.setCookies`：每 500 条分块，单块超时 15s，只新增/覆盖不删除。
  6. 单 session 失败记日志并继续；每轮可输出汇总日志。
- `--dry-run`：列出本轮将注入的 session 及原因、跳过的注册项及原因，不实际发 CDP。
- 重启后首轮无条件检查/注入一次（覆盖停机期间的变化）。
- systemd 部署下由 `abx-watch.service` 拉起，日志进 journald。

### F6 手动注入（`abx inject`）

- `abx inject --session <name> [--no-sync]`：对指定 session 注入当前 state（即使未注册；用于一次性调试/其他工具启动的 agent-browser session）。
- `abx inject --cdp <ws://... | http://host:port> [--no-sync]`：对任意 CDP 端点注入；`http://` 时先访问 `/json/version` 取 `webSocketDebuggerUrl`。
- `abx inject --all-managed`：等价于对注册表中所有 managed session 执行一次 `watchTick`（不等待 sidecar 变化）。
- `--json` 输出 `{ ok, data: { injected: [...], skipped: [...], errors: [...] } }`。

### F7 relay（`abx relay`）

- `abx relay [--listen host:port] [--target host:port]`，默认 `127.0.0.1:9999` → `127.0.0.1:9998`；典型用法 `--listen 10.37.52.33:9999`（IP 以配置为准）。
- TCP 双工转发；每入站连接一条到 target 的连接；单连接出错只销毁该连接并记录日志，不崩溃。
- 支持 `--json` 启动日志（可选）。

### F8 remote（`abx remote`）

- `abx remote up [--host <ssh-host>] [--port <port>]`（Mac 端）：
  - 先探测本机 `127.0.0.1:<port>` 是否有 Chrome 监听；没有则报错并提示打开 `chrome://inspect/#remote-debugging` 开启「Allow remote debugging」。
  - 后台运行带看护循环的 `ssh -N -R 127.0.0.1:<port>:127.0.0.1:<port> <host>`（参数含 `BatchMode=yes`、`ExitOnForwardFailure=yes`、`ServerAlive*`）；断线 3s 自动重连。
  - pid/日志：`~/.cache/abx/remote-<port>.pid` / `.log`。
- `abx remote status [--host ...] [--port ...] [--json]`。
- `abx remote down [--host ...] [--port ...]`：杀进程组并清理 pid 文件。
- `abx remote setup <ssh-host>` / `abx remote uninstall <ssh-host>`：见 F1。

### F9 全局 skill 安装（`abx skill`）

- `abx skill install [--name <skill-name>] [--force]`：
  - 默认 `--name agent-browser`，目标 `~/.agents/skills/<name>/SKILL.md`，**覆盖**已存在的同名官方 skill。
  - 内容 = 官方 agent-browser skill（discovery stub）改版：
    - 所有命令示例的 `agent-browser` 替换为 `abw`；
    - frontmatter `allowed-tools: Bash(agent-browser:*)` → `Bash(abw:*)`；`name` 按 skill 目录名；
    - 在正文追加「abx 扩展」章节：默认 cookie 同步与 `--no-cookie-sync`；`session id --scope worktree` 规范；什么时候不要同步；`abx watch` 与 `abx inject`；`abx remote up` / `abw --remote`；`abx doctor` 排错；局限（仅 cookie、DBSC、localStorage）。
  - 官方 skill 内容来源：从已安装的 agent-browser 包（`skills/agent-browser/SKILL.md`）读取；找不到时用 abx 内置副本（随 abx 发布更新）。
  - 备份旧文件（`SKILL.md.bak.<timestamp>`）或 `abx skill uninstall` 恢复。
- `abx skill uninstall [--name ...]`。
- 支持 `--dry-run` 查看将写入的内容摘要。

### F10 诊断与状态

- `abx doctor [--json]`：检查 agent-browser 解析路径与版本、agentcookie 二进制与版本、sidecar 更新时间与条数、state 新鲜度、relay/sink/watch 进程与端口、session 注册表、remote 隧道、skill 安装状态。
- `abx status [--json]`：人类可读的状态摘要（sidecar/state/活跃 managed session 数/最后注入时间）。

### F11 配置

- 位置：`~/.config/abx/config.toml`（支持 `ABX_CONFIG` 覆盖）；首次 `abx init` 生成带注释的默认配置。
- 字段（已实现）：`agent_browser_path`、`state_path`、`sidecar_db`、`watch.interval_ms`、`relay.listen`、`relay.target`、`remote.host`、`remote.port`、`domain_allowlist`、`domain_blocklist`、`cookie.max`。
- `[node]` 字段（v0.2）：`id`、`listen`（默认 `127.0.0.1:7940`）、`advertise`、`hub`、`node_key`（`init --as node` 自动生成的节点身份密钥，环境变量 `ABX_NODE_KEY`）、`token`（审批后自动写回/兼容手工配置）、`allowed_ports`（除 `remote.port` 外额外允许转发的目标端口列表，默认空）。

### F12 节点网络（v0.2）

- 命令：`abx hub [--id] [--listen] [--advertise] [--token]`（管理子命令 `abx hub pending|approve <id>|revoke <id>|nodes`）、`abx node [--id] [--listen] [--advertise] [--hub] [--token]`、`abx connect --node <id> [--remote <port>] [--local <host:port>] [--hub] [--token] [--once]`、`abw --node <id[:port]>`。
- 免 token 入网：`abx init --as node` 自动生成 `node_key`，节点发 `Enroll` 申请；hub 用 `hub-nodes.json`（0600，密钥仅存 SHA-256 摘要）管理 `pending/approved/revoked`，`approve` 后节点自动获取并持久化 `[node].token`；`revoke` 拒绝注册并轮换共享 token，其他已批准节点自动用 `node_key` 重新获取；旧共享 token 配置兼容。
- 模型：固定地址节点作为 `hub`（自身也是节点），其余节点主动连接 hub 注册并保持控制长连接；连接方先向 hub `lookup`，有直连地址先尝试直连（900ms 超时），失败或不可达改走 hub 中继。
- 默认监听 `127.0.0.1:7940`（仅回环）；跨机直连需显式 `--listen 0.0.0.0:7940`（监听非回环会告警）。`abx connect` 默认 `--local 127.0.0.1:0`（系统分配并打印实际地址）。
- 安全与限额：控制协议与转发连接都校验共享 token（非空、常量时间比较）；token 只保存在 0600 配置（`[node].token` / `ABX_NODE_TOKEN`），不在日志/状态/错误信息中回显；`advertise` 必须是合法 `host:port`；并发连接上限 256（hub/node/本地转发器各自），每节点中继并发上限 256；同一 IP 60s 内鉴权失败 10 次封禁 30s；协议为明文 TCP 无 TLS，仅限可信局域网/WireGuard。
- 目标端口白名单：默认只允许 `remote.port`（9222），额外端口需 `[node].allowed_ports`；目标节点与 hub 双侧校验，端口 0 永远拒绝。
- 中继：`RelayJoin` 必须带 `node_id` 且与 hub 记录的 `target_node` 一致；`stream_id` 为随机 16 字节 hex；目标节点失败/不可达通过 `RelayFailed` 快速回传；`pending_relays` 在失败/超时/取消/节点离线时清理。
- 可靠：控制连接双向 `Ping`/`Pong`（10s 间隔，35s 超时），node 断线按 2s→30s 指数退避 + 抖动重连；hub 可优雅关闭并通知节点；`--once` 转发中断返回非 0。
- 初始化：`abx init --as hub|node` 合并 `[node]` 配置、保留 `allowed_ports`、为旧无标记配置补 `# managed by abx` 标记（`uninstall` 可清理 token）、`--as hub` 清空旧上游 hub；id 缺省取主机名，hub token 缺省随机生成并打印，node 缺省自动生成 `node_key` 且不要求 token，默认监听 hub `0.0.0.0:7940` / node `127.0.0.1:7940`；macOS 写 plist 前创建 `~/.abx` 日志目录；安装 `abx-hub`/`abx-node` 常驻服务；`uninstall` 一并清理。
- 诊断：`abx doctor` 增加 `node` 检查（token 或 node_key 任一有效；缺 hub 且未安装 hub 服务时 warn）；`abx status` 输出 `node{id,listen,hub,hasToken,hasNodeKey}`。

## 7. 非功能需求

- **安全**：state/注册表 0600，目录 0700；sidecar 只读打开；日志不打印 cookie 值；下载校验 sha256（macOS 另验签名）；relay 默认只监听回环，对外监听需显式指定；remote 隧道仅绑定远端 127.0.0.1；节点网络默认只监听回环、token 常量时间校验、目标端口白名单、连接与鉴权限额。
- **可靠**：state 原子写；relay 单连接异常隔离；watcher 单 session 失败不影响其他；服务由 systemd/launchd 保活；remote 断线自动重连。
- **兼容**：macOS arm64、Linux x64（glibc）为首要目标；Linux arm64 / macOS x64 次之；需要 docker/CI 交叉构建。
- **性能**：state 生成 + 注入在典型 1500~3000 条 cookie 下应在秒级完成；watcher 空轮询开销极低。
- **可观测**：统一 `--json` envelope `{ok,data,error}`；带时间戳日志；`doctor` 作为排错入口。

## 8. CLI 总览

```
abx init [--as <role>] [--sink-url <url>] [--dry-run]
abx uninstall [--dry-run]
abx sync [--force] [--json]
abx watch [--interval <ms>] [--dry-run] [--json]
abx inject --session <name> | --cdp <url> | --all-managed [--no-sync] [--json]
abx relay [--listen host:port] [--target host:port]
abx remote up|status|down [--host <ssh-host>] [--port <port>] [--json]
abx remote setup|uninstall <ssh-host> [--dry-run]
abx agentcookie <args...>
abx skill install [--name <name>] [--force] [--dry-run]
abx skill uninstall [--name <name>] [--dry-run]
abx hub [--id <id>] [--listen <host:port>] [--advertise <host:port>] [--token <token>]
abx hub pending | approve <node-id> | revoke <node-id> | nodes
abx node [--id <id>] [--listen <host:port>] [--advertise <host:port>] [--hub <host:port>] [--token <token>]
abx connect --node <id> [--remote <port>] [--local <host:port>] [--hub <host:port>] [--token <token>] [--once]
abx doctor [--json]
abx status [--json]

abw [--no-cookie-sync] [--remote [port]] [--node <id[:port]>] <agent-browser 参数...>
```

## 9. 里程碑

| 阶段 | 内容 |
| --- | --- |
| M0 | Rust 工程初始化与 harness 基建（fmt/clippy/test/CI/release/deny/nextest/coverage 等） |
| M1 | 核心纯逻辑：state 生成（sidecar → storageState）、配置、`abx sync`、`abx relay` |
| M2 | CDP 注入 + `abx inject` + session 注册表 + `abx watch` |
| M3 | `abw` wrapper（参数注入、`--remote`、注册表写入、解析 agent-browser） |
| M4 | `abx init`（macOS/Linux，LaunchAgent/systemd）、`abx agentcookie` 包装与下载校验 |
| M5 | `abx remote up/status/down`、`abx remote setup`、skill 安装、`doctor/status` |
| M6 | 文档、安装脚本、内部/公开推广材料、真实环境端到端验证 |
| v0.2 | 节点网络（hub/node/connect、`abw --node`）与安全/可靠性加固（默认回环、端口白名单、中继身份校验、心跳/快速失败、限速限额） |

## 10. 开放问题

1. **分发方式**：GitHub Releases 预编译二进制（推荐，配合 cargo-dist）+ 安装脚本 / Homebrew tap / `cargo install`？远端 `abx remote setup` 走哪一种下载路径（curl install 脚本 vs 包管理器）？内网环境是否需要镜像源配置？
2. **agent-browser 获取**：`abw` 只解析已有的 agent-browser，还是 `abx init` 可以在缺失时引导安装（`npm i -g agent-browser` / `agent-browser install`）？远端 `abx remote setup` 是否负责安装 agent-browser？
3. **agentcookie 版本策略**：固定版本号随 abx 发布更新，还是支持配置任意版本？`abx upgrade` 行为？
4. **skill 的官方内容来源**：从已安装 agent-browser 包读取（需要能找到包路径），还是由 abx 内置并随 abx 发布？前者更新及时、后者不依赖包结构。
5. **配置格式**：TOML（Rust 生态常见）还是 JSON？
6. **watcher 注入策略细化**：sidecar 变化时对 managed session 是「全量重写 3000 条」还是「仅增量变化」？是否需要注入限流/去抖（例如 sidecar 5 秒内多次变化合并一次）？
7. **Mac 上是否默认安装 agentcookie source**：`abx init` 是否需要在 macOS 上自动完成 agentcookie source 的配置与配对（sink URL、shared_secret），还是将配对留给用户手动执行 `abx agentcookie pair`？

### 10.1 决策结论（v0.1 已实现）

1. **分发**：npm 主包 `abx-cli` + 4 个平台子包（`scripts/publish-npm.sh`）；GitHub Release 提供 `abx-<tag>-<platform>.tar.gz` 与 sha256。`abx remote setup` 走远端 `npm install -g abx-cli && abx init --as sink`（要求 Node.js >= 22 与 npm）。
2. **agent-browser 获取**：`abw` 只解析已有的 agent-browser（`ABX_AGENT_BROWSER` / 配置 / PATH）；缺失时提示 `npm i -g agent-browser`，不自动安装。
3. **agentcookie 版本策略**：固定版本 `v1.11.0` 随 abx 发布更新；托管于 `~/.local/share/abx/bin/agentcookie-v1.11.0`，支持 `ABX_AGENTCOOKIE` / `ABX_AGENTCOOKIE_MIRROR` / `ABX_AGENTCOOKIE_ASSET` 覆盖；未提供 `abx upgrade`。
4. **skill 来源**：优先读取已安装 agent-browser 包内 `skills/agent-browser/SKILL.md`，找不到时使用内置 stub。
5. **配置格式**：TOML（`~/.config/abx/config.toml`）。
6. **watcher 注入策略**：sidecar mtime 变化时对活跃 managed session 全量分块 `Storage.setCookies`（每块 500 条）；watch 轮询间隔由 `watch.interval_ms` 控制（最小 500ms），不额外去抖。
7. **配对**：`abx init` 只保证 `sink.yaml` / `source.yaml` 的关键字段（不覆盖已有字段与 `shared_secret`），配对与密钥交换由用户按 agentcookie 文档完成。
