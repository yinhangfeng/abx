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
   - 远端还要单独装 watcher、agent-browser，并通过节点网络接收 cookie。
4. **需要控制注入的范围与时机**
   - 不能把所有活跃浏览器都无脑写入 Mac 的 cookie：测试账号 session、公开浏览 session、通过 `--cdp` 连外部 Chrome 的 session 都不应被注入。

## 2. 产品定位

**`abx` 是 agent 浏览器登录态工具包（Agent Browser eXtension Kit）**：一个 Rust 编写的单二进制 CLI，把
内置的 Chrome Cookie 读取器（Chrome 登录态来源）与 `agent-browser`（agent 浏览器）组合起来，并把部署、同步、注入、远程调试隧道、skill 安装收敛到一个入口。

- 对外只主推一个仓库、一个主命令 `abx`，外加一个轻量的 `abw`（agent-browser wrapper）。
- 内部组件策略：**不 fork** `agent-browser`；Chrome Cookie 读取与钥匙串授权已内置于 `abx`，不再依赖外部 `agentcookie`；`agent-browser` 作为可选外部依赖由 `abw` 解析调用。
- 面向未来：cookie 来源（`CookieSource`）、session 发现（`SessionDiscoverer`）、浏览器后端都可替换；`state.json` 采用 Playwright `storageState` 兼容格式。

## 3. 目标与非目标

### 3.1 目标

- G1：Mac Chrome 登录后，远端 agent-browser 新建 session 自动带上 cookie（默认开启，可关）。
- G2：运行中的 managed session 在 Mac cookie 变化后自动增量重注入（watch），且只注入被允许的 session。
- G3：可以按需手动注入（指定 session 或任意 CDP 端点），并提供 dry-run 可观测。
- G4：`abx` 一条命令完成本机初始化：配置节点网络、按平台自动配置 cookie source/sink、安装 LaunchAgent / systemd、安装 skill。
- G5：节点网络支持任意节点（包括运行 `abx hub` 的机器，无需第二套配置/服务）经 `abw nodes` / `abw --cdp node://` / `abx connect --node` 连接其他节点上的 Chrome，也承载 cookie source → sink 的转发；无需 SSH 反向隧道或独立 relay。
- G6：单二进制分发、跨平台（macOS arm64、Linux x64 优先），安装流程可重复执行（幂等）、可卸载。

### 3.2 非目标（v1）

- 不同步 localStorage / IndexedDB / Service Worker（只同步 cookie；数据库类登录态如 DBSC 绑定会话不保证）。
- 不做网页自动化能力本身（完全委托 agent-browser）。
- 不 fork、不内嵌修改 agent-browser 源码；Chrome Cookie 读取为 abx 原生实现，不依赖外部 agentcookie 二进制。
- 不提供云端托管服务、不发送任何遥测。
- 不支持非 Chromium（Firefox/WebKit）的浏览器注入。
- 不做多用户/团队共享 cookie 的权限治理（假设单机单用户）。

## 4. 用户与典型场景

1. **单机远端开发机（如 n37）**：Mac 上 `abx init --as node` 自动成为 cookie source，再用 `abx node hub add <host[:port]>` 连接 hub（自动发现显示名/uid，无需本地别名）（入网不共享登录态；确认需要后用 `abx node peer set <peer> --send-cookie on` 授权向 hub 推送，也可用 `abx node peer add <名称> <hub>/<node-id> --send-cookie on` 同步给任意 sink 节点）；agent 在远端 sink 的任意 worktree 里用 `abw --session-scope worktree open <url>` 使用推送的快照并自动使用该 worktree 的独立 session；Mac 同机的本地 agent 用 agent-browser 原生 `abw --profile Default --session-scope worktree open <url>` 复用本机 Chrome 登录态。
2. **多 worktree 并行 agent**：`abw --session-scope worktree ...` 自动按 worktree 生成独立 session（底层 `agent-browser session id --scope <scope> --prefix abw-<scope>`）；互不干扰，各自有独立 Chrome。
3. **干净环境/测试账号**：`abw --no-cookie-sync ...` 启动的 session 不带 Mac cookie，也不会被 watcher 注入。
4. **用 Mac 上已登录的 Chrome**：Mac 作为 node 加入网络，其他节点 `abw --cdp node://mac-1 open <url>`（经节点网络转发；同一 `--session` 复用 session 级常驻本地转发器与固定端点；Chrome 144+ 通过 `DevToolsActivePort` 自动展开为 `--cdp ws://127.0.0.1:<本地端口>/devtools/browser/<id>`，旧版 Chrome 回退 `--cdp <本地端口>`；需要固定 tab 时自行追加 `--pin-tab`）。
5. **其他工具/自定义脚本**：`abx sync` 生成 `state.json` 供任意支持 Playwright storageState 的工具使用；`abx inject --cdp <url>` 给任意 CDP 端点注入。

## 5. 术语

| 术语 | 含义 |
| --- | --- |
| source | 通过 abx 内置 Chrome Cookie 读取器读取本机 Chrome cookie，并由 `abx node` 内置 worker 向目标节点推送快照的节点（macOS node 默认；Linux node 需显式 `--cookie-sync source`） |
| sink | 由 `abx hub`/`abx node` 自身在 `127.0.0.1:9998` 接收加密快照并按 source 写 sidecar 的节点（hub 或默认 Linux node，或显式设为 sink 的节点） |
| sidecar | sink 上按 source 保存的明文 cookie SQLite：`~/.agentcookie/sources/<source_id>/cookies-plain.db`；默认 source 记录在 `~/.agentcookie/sources/default`（旧兼容路径 `~/.agentcookie/cookies-plain.db` 仅在尚无默认 source 时兜底） |
| state | Playwright storageState 兼容 JSON：未指定 `--source` 的默认快照为 `~/.cache/abx/state.json`；显式 source（含 `--state node:` / `--profile node:` 与显式 `--source`，即使该 uid 恰好是默认 source）恒为 `~/.cache/abx/states/<source_id>.json`（0600） |
| managed session | 通过 `abw` 启动且未被 `--no-cookie-sync` 关闭同步的 agent-browser session |
| external session | `--cdp`（含 `node://`）/ `--auto-connect` 连接外部浏览器的 session，永不注入 |
| node network | 基于 hub/node 控制连接与直连/中继数据通道的 abx 节点网络，承载 `abx connect` / `abw --cdp node://` 与 cookie 转发 |
| cookie 同步 | source 节点内置 worker 经节点网络（应用层加密）直接推送到目标 sink 节点 127.0.0.1:9998，不再创建本地 9999 转发器 |

## 6. 功能需求

### F1 初始化与部署

- `abx init [--as hub|node] [--cookie-sync source|sink|off]`（缺省 `node`；不连接 hub，node 初始化后由 `abx node hub add <host[:port]>` 单独管理连接并自动发现 hub 显示名/uid）：
  - 节点网络：写入 `[node]` 配置（含 `role = "hub"|"node"`）并安装 `abx-hub` 或 `abx-node` 常驻服务（macOS LaunchAgent，Linux systemd user unit）；hub 默认监听 `0.0.0.0:7940`，首次自动生成内部网络 token 与自身 `node_key`（均不打印）并保留/生成可复用的客户端身份，node 默认监听 `127.0.0.1:7940` 并自动生成 `node_key` 向 hub 申请加入。
  - cookie 同步按平台自动配置：hub / Linux node 默认 `sink`（由 `abx hub` / `abx node` 自身监听 `127.0.0.1:9998` 接收 cookie 快照，并安装 `abx-watch`；Linux node 可用 `--cookie-sync source` 显式改为 source）；macOS node 默认 `source`（两者均由 `abx node` 内置 source watcher（`notify` 事件驱动 + 500ms debounce + 30 秒 baseline）在 Chrome cookie 变化时用 abx 内置 Chrome Cookie 读取器解密导出，经节点网络加密推送到各启用目标节点的 9998 端口）。不再生成 `sink.yaml` / `source.yaml`，也不安装外部 source/sink 守护进程。
  - source / sink / hub 都只安装 `abw` 与 skill（`abw` 由安装渠道提供），不再下载或校验外部 `agentcookie` 二进制。所有改动幂等、带 `# managed by abx` 标记；`--dry-run` 展示将要执行的动作；`abx uninstall` 可撤销。
- 不再提供独立 `source`/`sink`/`sink-only`/`runner` 角色、`--sink-url`、`--token` 与 `abx remote setup`。

### F2 Chrome Cookie 读取与钥匙串授权（原 agentcookie 包装已移除）

- `abx cookie setup-keychain`：验证内置读取器导出并处理平台授权。macOS：仅在交互终端执行一次钥匙串授权：提示输入登录密码（不落日志）→ 解锁 login keychain 并通过 `/usr/bin/security` 为 Chrome Safe Storage 设置 `apple-tool:,apple:` partition → 验证导出成功 → 将 `~/.cache/abx/cookie-source-state.json` 写回 `ok`。Linux：无需输入登录密码，直接验证当前 Secret Service/keyring 可读并执行一次导出（v10/basic 不依赖 keyring）。成功后后台 source worker 下一轮自动恢复导出/推送；授权失败写回 `needs_authorization`（非授权类错误写 `error`），验证失败保留导出状态，均返回非零退出码。
- 旧命令兼容：`abx agentcookie setup` 与 `abx agentcookie wizard set-keychain-access` 仅保留为 `abx cookie setup-keychain` 的弃用兼容别名（打印迁移提示）；旧 `--help` 输出新帮助；其它 `abx agentcookie ...` 参数直接以退出码 2 报错，不再透传外部二进制。
- 内置读取实现（`crates/abx/src/chrome_cookie/`）：
  - 支持 macOS 与 Linux + 本机 Google Chrome 默认 profile（macOS `~/Library/Application Support/Google/Chrome/Default/Cookies`；Linux `$XDG_CONFIG_HOME/google-chrome/Default/Cookies`（默认 `~/.config/google-chrome/Default/Cookies`））；仅支持默认 profile。SQLite 以只读 `immutable` 模式打开，不读取未 checkpoint 的 WAL 数据；单条 Cookie 解密失败会跳过并记录告警（不记录 Cookie 值），不阻断其余条目。
  - Chrome Cookie 解密：统一 `PBKDF2-HMAC-SHA1(password, "saltysalt", iterations, 16)` → AES-128-CBC（IV 16 空格、PKCS#7）；macOS `v10` 使用登录钥匙串密码、1003 次迭代；Linux `v10` 使用 `peanuts`、1 次迭代（basic password store，不访问 keyring），`v11` 使用 Secret Service 中的 Safe Storage 密钥、1 次迭代；均兼容 Chrome 127+ `SHA-256(host_key)` 前缀校验剥离；过滤 Google/YouTube DBSC session cookie；输出既有 `ExportedCookie` 格式与 `same_site` 取值（none/lax/strict/unspecified），sidecar 路径与状态文件格式保持兼容。Linux 按每条 Cookie 前缀懒加载密钥：纯明文/v10 数据不因 keyring 缺失失败。
  - 钥匙串/keyring 读取：macOS 通过 `/usr/bin/security` 读取 `Chrome Safe Storage` 密码并执行 partition 设置/重复项合并（先解锁 login keychain；读取现值失败绝不删除，删除/重建失败会报告是否可能丢失条目）；Linux 通过 D-Bus Secret Service（`secret-service` crate，面向 GNOME Keyring/libsecret）按 `application=chrome`（`chromium` 兜底）查询，优先 `Chrome Safe Storage`/`Chromium Safe Storage` 标签，只读取 unlocked item、不主动触发解锁弹窗；locked 归类为 `needs_authorization`。KDE KWallet 暂不支持。错误用 typed error 分类（超时/未授权/钥匙串/keyring 锁定/条目缺失/命令或 D-Bus 失败/非支持平台），摘要脱敏且不含 Cookie 值；已知限制：macOS 密码经 argv 传递且 `String` 未清零。
- `abx doctor` 的 source 检查项为 `chrome-cookies`：仅 `cookie_sync=source` 节点检查；非 macOS/Linux、macOS 缺少 `/usr/bin/security` 或缺少 Chrome Cookies 数据库时 warn。
- 已移除：外部 `agentcookie` 下载/校验/托管、`ABX_AGENTCOOKIE*` 环境变量支持、`blocklist.yaml` 生成与透传包装（旧环境变量若仍设置会在启动时打印弃用告警并忽略）；旧托管二进制与旧配置不主动删除（`abx uninstall` 仍按 managed 标记清理旧配置）。

### F3 `abw`（agent-browser wrapper）

**解析真实 agent-browser**
- 顺序：`ABX_AGENT_BROWSER` 环境变量 → abx 配置文件 `agent_browser_path` → PATH 中 `agent-browser` → 报错（附安装指引）。
- `abw --help` / `-h` 输出 `agent-browser --help` 并在其后追加 abw 扩展说明（不刷新 state、不注入、不注册）；`abw --version` 输出版本号。
- 不内置 agent-browser 二进制（可选依赖）。

**参数约定**

| 参数 | 行为 |
| --- | --- |
| 默认（未指定节点选择器） | 不注入任何远端 Cookie，**不再默认使用首个/默认 source**；普通命令不改写注册表（仅当已有托管归属且确认 session 已不活跃时清理），source/off/sink 一致 |
| `--state node:<source-uid>` | 一次性远端 source 快照：刷新对应 sidecar（`~/.agentcookie/sources/<source-uid>/cookies-plain.db`）后在命令前注入原生 `--state <cache>/states/<source-uid>.json`（显式节点选择器始终用稳定 uid 路径，即使该 uid 是默认 source）；`node:` 由 `abw` 消费，不透传给 agent-browser，不创建持久 profile；与原生 `--profile`/`--state`、`--no-cookie-sync`、外部目标及本机 `[node].id` 互斥/拒绝（退出码 2）；无快照退出码 1；旧 `--cookie-source` / `ABX_COOKIE_SOURCE` 已移除并返回迁移提示（退出码 2） |
| `--profile node:<source-uid>` | 托管持久 Chrome profile：目录 `<data_dir>/profiles/node/<source-uid>`（默认 `~/.local/share/abx/profiles/node/<source-uid>`，`ABX_DATA_DIR` 可覆盖），首次自动创建并设 0700（拒绝符号链接/非目录）；实际向 agent-browser 传 `--profile <绝对路径>`（不透传 `node:`）；启动前用最新 state 静默执行 `state load` bootstrap，保留命令前后出现的全局 launch flags；运行中由 watcher 增量注入；远端同名 Cookie 覆盖本地，本地独有 Cookie 与非 Cookie 数据保留；与 `--state node:`、原生 `--profile`、`--no-cookie-sync`、显式 `--state`、外部目标互斥（退出码 2）；无快照/刷新失败非 strict 告警后用本地/空 profile 继续、strict 退出 1；bootstrap 失败非 strict 告警继续、strict 退出 1；活跃 session 须保持同一 profile，同 profile 被另一活跃 session 占用或 `--state` 接管时拒绝（退出码 2） |
| 同机 Chrome 登录态 | 不经 abx 导出/注入：透传 agent-browser 原生 `--profile <name|path>`（非 `node:` 取值原样透传；把本机 Chrome profile 复制为临时只读快照，支持独立 session；不触发远端 Cookie 注入），或用 `--cdp <port|url>`/`--auto-connect` 连接运行中的 Chrome；`abw` 不读取本机 Chrome（source 节点导出仅由后台 source worker 为跨节点推送执行） |
| 跨节点快照刷新 | 显式 `--state node:<source-uid>` / `--profile node:<source-uid>` 会刷新对应 source 快照；state 模式无快照退出 1，刷新失败默认告警并剥离 `--state` 继续、strict 退出 1；profile 模式启动前用最新快照 bootstrap（已运行同一 session 复用时不重复 bootstrap），无快照或刷新失败非 strict 告警后继续、strict 退出 1；state 0600、profile 目录 0700；不打印 Cookie 值；信息命令/外部目标/显式 state/`--no-cookie-sync`/未指定节点选择器不刷新。两种显式节点模式的注册表均记录 `cookieSource=<source-uid>`；profile 模式另记 `profile="node:<source-uid>"`。同一 session 的普通后续命令只要 session 活跃就保留归属；活跃 session 只能继续同一 source：换 source 或注册表没有来源记录（`--cdp`/原生 profile/旧版本启动）都退出 2；仍在占用托管 profile 的活跃 session 切换到外部目标/原生 profile 也退出 2（先 close）；`session list` 探测失败时 profile fail-closed、state 沿用告警继续的降级行为 |
| `--no-cookie-sync` | 不读取/刷新/注入，记录该 session 为 disabled（watcher 不碰）；session 活跃或活跃状态未知时保留已有 `cookieSource`/`profile`，之后在同一 session 再用 `--state`/`--profile node:<source-uid>` 即恢复 `cookieSync=true`；与节点选择器/`--strict-cookie-sync`/外部目标互斥（退出码 2）。`ABX_NO_COOKIE_SYNC` 已移除：设置后仅打印一次提示，不再影响行为 |
| `--strict-cookie-sync` | 远端快照同步失败或 profile bootstrap 失败时退出 1（默认只告警继续启动）；仅 managed Cookie 模式有效，不能与外部目标/显式 state/`--no-cookie-sync` 同时使用；未指定节点选择器时没有可校验步骤，提示后忽略（不报错） |
| `--session-scope <worktree|cwd|git-root|off>` / `ABX_SESSION_SCOPE=<scope>` | 未显式传 `--session` / `AGENT_BROWSER_SESSION` 且不存在 `--session`/`--session=` 标志（含悬空形式）时，调用 `agent-browser session id --scope <scope> --prefix abw-<scope>` 生成 session id 并注入 `--session <id>`（显式 `--session` / 环境变量优先）；`off` 关闭；CLI 优先于环境变量，CLI 非法/缺值或非信息命令的环境变量非法退出码 2；信息命令不触发推导且不解析 `ABX_SESSION_SCOPE`；`--no-cookie-sync` / 显式 `--state` / 外部 Chrome 目标下仍生成并注入 session（分别注册为 disabled / external，不做 Cookie 注入）；推导失败或返回空/非法 id 时告警并回退默认 session（未隔离），注册表顶层记录 `sessionScopeFallback`（含 `scope` 与 `updatedAt`）；合法 id 允许 ASCII 字母数字与 `-_.`、长度 1–128、不能以 `-`/`.` 开头；推导子进程 10s 超时 |
| 用户已显式传 `--state` 或设置 `AGENT_BROWSER_STATE` | 不覆盖、不刷新、记为 disabled；与 CLI Cookie 参数互斥（退出码 2） |
| `--cdp <port|url>` / `--auto-connect` | 原生外部 Chrome 目标：原样透传给 agent-browser；不导出/不注入/不刷新，记录为 external |
| `--cdp node://[<hub>/]<id>[:port]` | 经 abx 节点网络连接远端节点 Chrome：`abw` 消费该取值，为当前 session 维护 `127.0.0.1` 上的常驻本地转发器，并改写为原生 `--cdp <本地端口>` 或 `--cdp ws://127.0.0.1:<本地端口>/devtools/browser/<id>`；同一 session 后续命令复用同一端口与 CDP 端点（`close`/`close --all`/空闲 TTL 清理，`ABX_FORWARD_IDLE_SECS` 可调）；不导出/不注入 Cookie，记录为 external；`--remote` / `--node` 已移除 |
| `--pin-tab` / `--no-pin-tab` | agent-browser 原生选项，原样透传；`abw` 不再自动注入，也不参与任何冲突校验。需要固定 tab 时由使用者自行追加（多 session 共用一个 Chrome 时通常需要） |
| 外部目标互斥 | `--cdp`（含 `node://`）/ `--auto-connect` 最多选一种，且不能与 `--state node:<source-uid>` / `--profile node:<source-uid>` / `--no-cookie-sync` / `--strict-cookie-sync` 或显式 `--state` 同时使用；CLI 冲突退出码 2 |
| `--` | 强制后续参数透传给 agent-browser |

- 退出码原样透传；找不到 agent-browser 返回 127；sink 快照同步失败默认只警告不阻断，除非 `--strict-cookie-sync`。
- 参数优先级：CLI > 环境变量 > 配置/角色 > 默认值；不新增 `ABX_STRICT_COOKIE_SYNC` 等环境变量。查询改为子命令：`abw nodes [--hub <HUB>] [--all] [--json]` 与 `abw cookie-sources [--json]`（不再支持根级 `--list-nodes`/`--list-cookie-sources`）。
- 可执行路径解析必须避免递归调用自身（若 PATH 中的 `agent-browser` 指向 shim，需要检测并跳过）。

**session 注册表**（`~/.cache/abx/sessions.json`，0600）

- 写入由本次命令的 Cookie 意图决定（不再以“argv 里有没有 `--session`”为准），key 为实际挂载的 session 名：
  - 显式选择（`--state node:` / `--profile node:`）：`cookieSync=true`、`kind=managed`、`cookieSource=<uid>`；profile 模式另记 `profile="node:<uid>"`。
  - `--no-cookie-sync`：`cookieSync=false`；session 活跃或活跃状态未知时保留已有 `cookieSource`/`profile`，确定不活跃时清空。之后在同一 session 再用 `--state`/`--profile node:<uid>` 会把 `cookieSync` 恢复为 true。
  - 原生 `--profile`/`--state`：清空归属，记 `managed`/`false`；`--cdp`（含 `node://`）/`--auto-connect`：清空归属，记 `external`。
  - 普通命令：不写注册表；仅当该 session 已有条目且确认不活跃时清理归属（浏览器会被重新拉起且不带托管 profile/state）。
- 已活跃 session 只能继续同一 `cookieSource`：换 source，或注册表没有来源记录（`--cdp` / 原生 `--profile` / 旧版本启动）都退出 2，避免 watcher 把新来源注入未知浏览器。
- 仍占用托管 profile 的活跃 session 不允许切换浏览器目标（外部目标 / 原生 profile）：先 close，避免 profile 占用记录提前释放导致并发启动同一 user-data-dir。
- `session list` 探测失败时 profile 模式 fail-closed；state 模式沿用“告警后继续”的降级行为。
- session 名解析：`--session <name>` > `AGENT_BROWSER_SESSION` > （开启 `--session-scope <worktree|cwd|git-root>` / `ABX_SESSION_SCOPE=<scope>` 且没有 `--session`/`--session=` 标志时）按作用域自动生成的 session > `default`（agent-browser 的默认 session 名）；注册表始终以该名字为 key。
- `--state` 建立的托管归属算持续托管：后续普通命令不重复注入 `--state`，但注册表保留来源，watcher 继续按 `cookieSource` 续注。
- 探测失败且仍注入 `--state` 时打印一次“页面可能被重置”的告警。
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

### F7 cookie 同步经节点网络（abx 原生同步，原 `abx relay` 已移除）

- hub / Linux node 默认 `cookie_sync = "sink"`：由 `abx hub` / `abx node` 自身在 `127.0.0.1:9998` 提供 sink 服务（不再由 agentcookie 监听），接收加密快照并写入 sidecar；`abx watch` 监听 sidecar 变化注入 managed session。
- macOS node 默认 `cookie_sync = "source"`，Linux node 默认 `sink`（可显式 `--cookie-sync source`）：任意两个节点之间都可以同步 cookie，同步关系统一由 **`[[node.peers]]`** 表表达（同时承载 cookie 出站与 Chrome 入站授权）：每条 peer 包含本机唯一名称、所属已配置 hub uid（`hub`）、目标 `node_id` 显示名与目标稳定 `node_uid`（`hub` 表示 hub 自身）、`enabled`（默认 `true`）、`send_cookie`（本机是否向对端推送 cookie，默认 `false`）与 `allow_chrome`（是否允许对端连接本机 Chrome，默认 `false`）。`abx node hub add <host[:port]>` 先握手发现 hub 当前显示名与稳定 uid，再默认创建一个指向该 hub 自身、`send_cookie = false` 的 peer，已有 peer 的授权保持不变；`abx node peer list|add <name> <hub>/<node_id> [--send-cookie on|off] [--allow-chrome on|off]|set|on|off|remove` 管理；旧 `[[node.cookie_targets]]` 只在读取配置时自动迁移为 peers，旧 `abx node cookie` 命令已移除。
- 内置 Chrome Cookie 读取器只作为 source 的本机读取器：`abx node` 内置 source watcher 用 `notify` 监听 Chrome Cookies 父目录（`Cookies` / `-wal` / `-journal` / `-shm`），500ms debounce 后用内置 `ChromeCookieReader` 导出完整快照；启动立即推一次，之后 30 秒最小推送间隔 + 30 秒 baseline（DB 签名含 mtime/size/首尾采样哈希，baseline 与 fallback 统一受最小间隔约束），watcher 失败降级 3 秒轮询且运行中每 5 分钟重建，每目标失败按 30s→60s→…→30m 退避（ADR 0027）；对每个 `enabled && send_cookie` 的 peer，经节点网络隧道连接目标节点的 9998 端口，并以目标所属 hub 的 `network_token` 做应用层加密（SHA-256 密钥流 + HMAC-SHA256，token 派生 enc/mac 子密钥）与帧协议（4 字节长度 + JSON `CookieEnvelope`，上限 32 MiB）推送。不再生成 `source.yaml`/`sink.yaml`、不再派生/写入 `shared_secret`，也不再安装独立的 agentcookie-source/agentcookie-sink 服务。macOS Keychain 或 Linux Secret Service 未授权时导出失败会把 `~/.cache/abx/cookie-source-state.json` 写为 `needs_authorization`；macOS 暂停后台导出（不再按事件/baseline 反复重试触发系统弹窗），Linux 不暂停并由 baseline/事件周期重试，keyring 解锁后自动恢复；`abx cookie setup-keychain` 完成平台授权/验证成功后写回 `ok`，下一轮自动恢复导出与推送（见 ADR 0020 / 0029 / 0030）。
- sink 使用当前配置的 `node.network_token` 及各 `[[node.hubs]].network_token` 依次认证快照，因此支持同一 sink 同时连接多个不同 token 的 hub；**sink 不按来源节点做白名单**，是否推送由源节点 `send_cookie` 决定（安全边界在源节点出站），接收端对已批准节点的推送按 `source_id` 接收保存。认证通过后按 `source_id`（source 节点稳定 uid；旧版按 `[node].id` 的默认指针在升级后首次认证推送时自动迁移）原子写入 `<home>/.agentcookie/sources/<source_id>/cookies-plain.db`（0600，目录 0700），完整快照替换该 source 的 sidecar（空快照可清空该 source 的 cookie）；首个成功推送的 source 原子写入 `<home>/.agentcookie/sources/default` 成为默认 source 且之后不变，其他 source 的快照也会保留。
- sink 可用 `abx cookie pull --node <uid|显示名>` 通过 hub 控制面让 source 立即补推一次（不新增 source 端口，复用 9998 push 与加密/ACK）；`abw --state/--profile node:<uid>` 启动时按 `meta.receivedAt` 与 `ABX_COOKIE_MAX_AGE_SECS`（默认 120 秒；负数/非数字回落默认）自动补拉，未配置 hub 时跳过；没有 `abw --fresh`，强制刷新走 `abx cookie pull`（ADR 0028）。默认 source 的 sidecar/state 路径保持兼容（`~/.cache/abx/state.json`）；其他 source 及所有显式节点选择器的 state 为 `~/.cache/abx/states/<source_id>.json`。`abw` 通过 `node:` 命名空间选择 sink 上的远端 source：`--state node:<source-uid>` 为一次性快照注入，`--profile node:<source-uid>` 为自动创建且持久化的托管 profile（`<data_dir>/profiles/node/<uid>`，启动前 bootstrap 最新快照并传入 `--profile <绝对路径>`），省略则不注入任何远端 Cookie，不再自动使用默认 source；`node:` 由 abw 消费，其他 `--profile <name|path>` 仍透传给 agent-browser。`abx sync|watch|inject --source <id>` 支持指定 source，默认 source 指针只服务未传 `--source` 时的默认行为与未记录 `cookieSource` 的旧 session。默认 `abx watch` / `abx inject --all-managed` 扫描全部 source 分组并按每条 session 的 `cookieSource` 精确注入（已知 source 加载失败记 `source-unavailable`，未知来源记 `other-source`）；`--source <id>` 仍为单 source 模式并将不匹配 session 跳过为 `other-source`。`abw` 不再读取本机 Chrome；同机登录态改用 agent-browser 原生 `--profile` 或 `--cdp`/`--auto-connect`，不经过 abx 推送。远端推送仅由 source worker 按 `send_cookie` 出站控制，`send_cookie=off` 的保证不变。
- sink 节点的 9998 自动加入节点转发端口白名单；不再监听公网 9999，也不再需要独立 `abx relay`。

### F8 远程 Chrome（原 `abx remote` / SSH 反向隧道已移除）

- 任意节点运行 `abx connect --node <id> [--remote <port>] [--local <host:port>] [--once]` 或 `abw --cdp node://<id>[:port]`，经节点网络（优先直连，失败回退 hub 中继）访问目标节点 `127.0.0.1:<port>`；`abw --cdp node://` 为每个有效 session（缺省 `default`）启动 detached 常驻转发器（隐藏子命令 `abw __forwarder`），首次在 per-session 文件锁下创建，后续校验 PID/启动标识/目标兼容后复用同一 loopback 端口与端点（`chrome_ws_path`/`node_uid` 迟到解析只原地更新元数据不换端口），`close`/`close --all`（无论 agent-browser 退出码）或空闲 TTL（默认 3600s）停止并清理元数据，同 session 切到本机/`--cdp` 目标时回收旧转发器，避免每条命令重建 CDP 连接重复触发 Chrome 授权弹窗；运行 `abx hub` 的机器同样适用：客户端路由由统一 `NodeClient` 提供，普通 node 取 `[[node.hubs]]`，hub 使用一条 self-uplink（名称为 `[node].id`，地址由 `[node].listen` 映射为回环地址：`0.0.0.0`→`127.0.0.1`、`::`→`::1`；监听具体非回环 IP 时明确报错），线协议 `source_node` 为 hub 稳定 uid（`"hub"` 仍保留为管理/peer 目标别名），token 用 `[node].network_token`，`node_key` 按 uid/兼容盐从 `[node].node_key` 计算。
- `abw nodes [--hub <HUB>] [--all] [--json]` 查询当前可连接节点 Chrome（默认仅 `online && allowed`，`--all` 含离线/被拒绝及原因）；`abw cookie-sources [--json]` 查询可用 cookie source 与默认 source。
- 目标机器 Chrome 需打开 `chrome://inspect/#remote-debugging` 并开启「Allow remote debugging」；`abw --cdp node://` 优先读取目标节点 `DevToolsActivePort` 中的浏览器级 WebSocket 路径并展开为 `--cdp ws://127.0.0.1:<本地端口><path>`，无该文件（旧版 Chrome）时回退 `--cdp <本地端口>`（是否 `--pin-tab` 由使用者决定），记录为 external（不注入 state）。连接方须具备 `[node].id` 与 `[node].node_key`（hub 也有 `node_key` 并与普通 node 共享派生规则；分别用于向 hub/目标证明来源身份）。Chrome 144+ 的新版调试开关不提供 `/json/version`，只在用户数据目录写入 `DevToolsActivePort`（两行：端口、`/devtools/browser/<uuid>`）；目标节点在 `AccessProbeResult` / `ChromeNodeInfo` 中可选返回 `chrome_ws_path`（`abw nodes --json` 显示为 `chromeWsPath`），字段缺省兼容旧节点。自定义 Chrome 用户数据目录可通过 `ABX_CHROME_USER_DATA_DIR` 指定。Chrome 144+ 的远程调试授权按新的浏览器级 CDP 连接确认：同一 `--session` 经 `abw --cdp node://` 访问同一目标时，常驻转发器保持同一 loopback 端口和端点，后续命令复用连接，仅首次建立 CDP 连接时需在目标机器点击「允许」；新 session、`close` 后重开或转发器/agent-browser daemon 重建后再次确认属于 Chrome 安全边界，abx 不自动点击或绕过。`abw --session <id> close` 无论 agent-browser 退出码如何都会尽力停止对应转发器，`close --all` 停止全部。
- Chrome 入站控制：`[node].chrome_access = "all" | "allowlist"`（默认 `all`）；`allowlist` 时仅 `[[node.peers]]` 中 `enabled && allow_chrome` 且 `hub`（hub uid）/`node_uid`（兼容旧 `node_id`）匹配的来源可访问本机 Chrome（cookie sink 9998 不受限，由 `send_cookie` 控制）；目标节点已有 peer 不变，hub 自身来源为 `node_id = "hub"` 与 hub uid。连接方通过 hub `Authorize` 获取目标节点签发的一次性 grant（30s TTL，绑定 hub/来源/来源密钥摘要/端口），直连与中继都必须携带并消费一次；目标节点每次实时读取配置复核。所有来源（含 hub）的 grant 都绑定并校验非空来源密钥摘要，校验失败不烧毁 grant。
- 不提供 `abx remote up/status/down/setup/uninstall`。

### F9 skill（`abx skill` 展示 abx 自身；`abw skill` 管理改版 agent-browser）

- **abx 自身 skill**：随 CLI 发布的 `crates/abx/skills/abx/SKILL.md`（编译时 `include_str!` 进二进制），遵循 writing-for-agents：frontmatter `name: abx`，description 覆盖安装 abx / hub-node 接入与审批 / cookie 同步 / 远程 Chrome / 诊断触发分支，`allowed-tools: Bash(abx:*), Bash(abw:*), Bash(npm:*), Bash(ssh:*)`；正文为带完成标准的接通机器工作流（安装 → hub → node → 审批 → 验证）、使用链路（登录态复用、远端 Chrome）、诊断与边界。
  - `abx skill show [--json]`：只读输出该 skill，不落盘、不安装；`--json` 输出 `{ ok, data: { name: "abx", source: "embedded", content } }`。abx 不提供 skill install/uninstall。
- **abw 改版 agent-browser skill**（最初设计）：读取已安装 agent-browser 包的官方 `skills/agent-browser/SKILL.md`（找不到时用内置 stub），把 `agent-browser` 替换为 `abw`，frontmatter `name` 改写为 `agent-browser`，追加「abx 扩展」章节（默认同步与关闭、session 规范、不同步场景、`abx watch`/`inject`、节点网络 `abw --cdp node://` / 本机 `abw --cdp <port>`、`abx doctor`/`status` 排错、仅 cookie/DBSC 局限），末尾带 `<!-- managed by abx -->` 托管标记。
  - `abw skill install [--force] [--dry-run]`：写入 `~/.agents/skills/agent-browser/SKILL.md`；覆盖前备份旧文件（`SKILL.md.bak.<timestamp>`），未 `--force` 时已存在报错；`--dry-run` 只打印摘要。
  - `abw skill uninstall [--dry-run]`：恢复最新备份或删除。
  - `abx init` 自动安装 `abw` 并执行同一安装逻辑（强制覆盖并备份）；`abx uninstall` 恢复备份或删除。
- `doctor` / `status` 检查默认 `~/.agents/skills/agent-browser/SKILL.md` 是否存在且含托管标记。
- `abw skills ...` 与 `abw session id ...` 属于纯信息命令：透传给 agent-browser，不刷新 state、不注入 `--state`、不写 session 注册表。

### F10 诊断与状态

- `abx doctor [--json]`：核对 PATH 中的 `abw` 路径和版本与当前 abx 是否匹配，检查 agent-browser 解析路径与版本、内置 Chrome Cookie 读取环境（仅 `cookie_sync=source` 节点检查 `chrome-cookies`：非 macOS、缺少 `/usr/bin/security` 或 Chrome Cookies 数据库时 warn；sink/off 节点不产生该项告警）、source 状态（`cookie-source`：状态文件为 `needs_authorization`/`error` 时 warn 并提示运行 `abx cookie setup-keychain`）、sink 的 sidecar/state（区分等待首次快照和已有文件损坏；纯 source 不要求本地接收快照）、节点配置/服务、session 注册表、skill 安装状态。
- `abx status [--json]`：人类可读的状态摘要（sidecar/state/活跃 managed session 数/最后注入时间、默认 cookie source 与全部 source 状态、`cookieSourceState`（source 导出状态、最近成功时间、错误摘要与授权提示，无状态文件时为 null）、node 的 role/id/listen/hubs/peers/hasNetworkToken/hasNodeKey/cookieSync/chromeAccess、skill）。

### F11 配置

- 位置：`~/.config/abx/config.toml`（支持 `ABX_CONFIG` 覆盖）；首次 `abx init` 生成带注释的默认配置。
- 字段（已实现）：`agent_browser_path`、`state_path`、`sidecar_db`、`watch.interval_ms`、`remote.port`、`domain_allowlist`、`domain_blocklist`、`cookie.max`。
- `[node]` 字段（v0.2）：`role`（`hub|node`，可缺省供旧配置自动迁移；`abx init` 总是写入）、`uid`（由 `node_key` 确定性派生的不可变稳定身份，可省略自动补齐）、`id`（可改名且网络内唯一的显示名）、`listen`（默认 `127.0.0.1:7940`）、`advertise`、`node_key`（hub 与 node 都由 `init` 自动生成的节点身份根密钥，无环境变量覆盖；按 uid/兼容盐派生）、`network_token`（仅 hub 角色自身 token）、`cookie_sync`（`off|source|sink`）、`chrome_access`（`all|allowlist`，默认 `all`）、`allowed_ports`（除 `remote.port` 与 sink 9998 外额外允许转发的目标端口列表，默认空）。多个上游 hub 存于 `[[node.hubs]]`：`uid`、`name` 显示名快照、`key_salt` 旧配置盐、`address`、`network_token`（各 hub 审批后自动写回，无手工参数/环境变量；hub 角色不使用）；统一对端表存于 `[[node.peers]]`：`name`、`hub`（hub uid）、`node_id`（目标显示名，默认 `hub`）、`node_uid`（目标稳定 uid）、`enabled`（默认 `true`）、`send_cookie`（默认 `false`）、`allow_chrome`（默认 `false`），它是本机资源授权表而非路由表；旧 `[[node.cookie_targets]]` 读取时自动迁移。

### F12 节点网络（v0.2）

- 命令：`abx hub [--id] [--listen] [--advertise]`（管理子命令 `abx hub rename <new-id>|pending|approve <id>|revoke <id>|nodes`）、`abx node [--id] [--listen] [--advertise]`（管理子命令 `abx node rename <new-id>|hub add <host[:port]>|list|remove`、`abx node peer list|add|set|on|off|remove`、`abx node chrome-access [all|allowlist]`；hub 角色下 `abx node hub list` 展示自身 self-uplink，`add/remove` 明确拒绝并提示无需上游 hub）、`abx init --as node`（默认角色，初始化与连接 hub 分离）、`abx connect --node <id> [--remote <port>] [--local <host:port>] [--hub] [--once]`、`abw --cdp node://[<hub>/]<id>[:port]`、`abw nodes [--hub] [--all] [--json]`、`abw cookie-sources [--json]`；均无 `--token` 参数。
- 免 token 入网：`abx init --as node` 自动生成 `node_key`，节点通过 `abx node hub add` 连接的一个或多个 hub 分别发送 `Enroll` 申请（每个 hub 从 `node_key` 独立派生申请密钥）；hub 用 `hub-nodes.json`（0600，密钥仅存 SHA-256 摘要）管理 `pending/approved/revoked`，`approve` 后节点自动获取并持久化对应 `[[node.hubs]].network_token`；`revoke` 拒绝注册并轮换共享 token，其他已批准节点自动用 `node_key` 重新获取；仅 approved 登记节点可注册，未登记节点即使持有共享 token 也拒绝（无旧模式兼容）。
- 模型：固定地址节点作为 `hub`（自身也是节点），其余节点主动连接 hub 注册并保持控制长连接；连接方先向 hub `lookup`，有直连地址先尝试直连（900ms 超时），失败或不可达改走 hub 中继。
- 默认监听 `127.0.0.1:7940`（仅回环）；跨机直连需显式 `--listen 0.0.0.0:7940`（监听非回环会告警）。`abx connect` 默认 `--local 127.0.0.1:0`（系统分配并打印实际地址）。
- 安全与限额：控制协议与转发连接都校验共享 token（非空、常量时间比较）；`Register`/`Authorize`/`ListChrome` 及 allowlist 授权请求由 hub 校验 `node_key` 派生身份（未登记/密钥不匹配返回 `InvalidIdentity`；hub 自身线协议来源为 hub uid，仅允许本机回环，并须匹配 hub 自身 `role = "hub"` + `node_key` 派生的非空密钥摘要，空密钥/伪造密钥拒绝）；token 只保存在 0600 配置（hub 自身的 `[node].network_token` 与 node 的 `[[node.hubs]].network_token`），不在日志/状态/错误信息中回显；`abw --cdp node://` session 转发器的启动规格/元数据/停止标记位于 `<cache_dir>/forwarders/`（目录 0700、文件 0600），只包含 pid/启动标识/本地端口/目标标识与版本，不含 token/`node_key`，常驻转发器仅监听 `127.0.0.1` 且每条新连接重新读取配置并走现有鉴权/allowlist/grant；`advertise` 必须是合法 `host:port`；并发连接上限 256（hub/node/本地转发器各自），每节点中继并发上限 256；同一 IP 60s 内鉴权失败 10 次封禁 30s；按 ADR 0017 + 0018 + 0019，审批即信任且传输仍为明文 TCP 无 TLS（跨公网需 WireGuard/Tailscale/SSH），但资源授权有明确边界：cookie 出站由源节点 `send_cookie` 控制、sink 不做来源白名单；Chrome 入站由目标节点 `chrome_access`（默认 `all`）与 `allow_chrome` 控制，allowlist 连接使用 hub 签发的 30s 一次性 grant（绑定 hub/source/来源密钥摘要/port，最多 1024 条；目标节点消费 grant 时校验呈现者 `source_node` 与 `node_key` 摘要，失败不消耗 grant，并实时读配置复核）。
- 目标端口白名单：默认只允许 `remote.port`（9222），sink 节点自动加入 9998，额外端口需 `[node].allowed_ports`；目标节点与 hub 双侧校验，端口 0 永远拒绝。
- 中继：`RelayJoin` 必须带 `node_id` 且与 hub 记录的 `target_node` 一致；`stream_id` 由 CSPRNG 生成 16 字节 hex；目标节点失败/不可达通过 `RelayFailed` 快速回传；`pending_relays` 记录过期时间并在失败/超时/取消/新请求/节点离线时清理，晚到 `RelayJoin` 回错误后关闭连接。
- 协议与连接加固：控制消息使用 `NodeEnvelope` 信封携带 `version`（当前 3，不支持版本断开）与可选 `req_id`（响应原样回显）；所有节点网络 TCP 连接启用 keepalive（30s 空闲 / 10s 间隔 / 3 次重试）；配置、state 与 session 注册表的读改写使用 `.lock` 进程间锁。
- 可靠：控制连接双向 `Ping`/`Pong`（10s 间隔，35s 超时），node 断线按 2s→30s 指数退避 + 抖动重连；hub 可优雅关闭并通知节点；`--once` 转发中断返回非 0。
- 初始化：`abx init --as hub|node` 合并 `[node]` 配置、写入 `role`、保留 `allowed_ports`、`chrome_access` 与已有 `[[node.peers]]`、为旧无标记配置补 `# managed by abx` 标记（`uninstall` 可清理）；`--as hub` 清空上游 `[[node.hubs]]`（hub 不需要上游路由），但保留/生成 `node_key`（已有 key 不替换）；`--as node` 生成/保留 `node_key`；id 缺省取主机名，hub 网络 token 缺省随机生成且不打印，node 缺省自动生成 `node_key` 且不要求 token；默认监听 hub `0.0.0.0:7940` / node `127.0.0.1:7940`；自动配置 cookie source/sink（source 仅配置角色并使用内置读取器，不再下载二进制或写 blocklist；sink 仅安装 `abx watch` 服务）；安装 `abx-hub`/`abx-node`（sink 额外 `abx-watch`）；`uninstall` 一并清理带托管标记的文件。旧版 hub 配置（缺 `role`、无 hubs、有 `network_token`、缺 `node_key`）在 `abx hub` 启动或客户端命令加载时持锁原子迁移：补 `role = "hub"` 与 `node_key`（0600），保留 id/listen/token/peers 与审批注册表，不轮换 token；普通/mixed 配置不改写。
- 诊断：`abx doctor` 增加 `node` 检查（network_token 或 node_key 任一有效；hub 角色必须有 node_key 并展示 self-uplink；普通 node 缺 hub 且未安装 hub 服务时 warn）；`abx status` 输出 `defaultCookieSource`、`cookieSources[{id,default,cookies,modifiedAt,statePath,stateExists}]`、`cookieSourceState{status,updatedAt,lastSuccessAt,lastError,hint}|null` 与 `node{role,id,listen,hubs[{name,address,hasNetworkToken}],peers[{name,hub,nodeId,enabled,sendCookie,allowChrome}],hasNetworkToken,hasNodeKey,cookieSync,chromeAccess}`（字段名以实际 JSON 为准，不输出 token）。

## 7. 非功能需求

- **安全**：state/注册表 0600，目录 0700；sidecar 只读打开；日志与错误输出不打印 cookie 值；`abw` 不再导出本机 Chrome Cookie（同机使用 agent-browser 原生 `--profile` / `abw --cdp`，source 节点导出仅供授权跨节点推送）；不再下载外部 agentcookie 二进制；内置读取器只读打开本机 Chrome 数据库；cookie sink 只监听回环 127.0.0.1:9998，快照经节点网络隧道传输时在应用层加密并做 HMAC 认证；source 目录名校验仅允许 `[A-Za-z0-9_.-]` 且拒绝 `default`/`.` 开头；节点网络默认只监听回环、token 常量时间校验、目标端口白名单、连接与鉴权限额；节点网络信任模型为审批即信任（ADR 0017），资源授权按 ADR 0018（cookie 源节点 `send_cookie` 出站控制、Chrome 目标节点 `chrome_access`/`allow_chrome` 入站控制 + hub 身份校验与一次性 grant）；配置/state/注册表读改写由 `.lock` 进程间锁保护。
- **可靠**：state 原子写；单条转发连接异常隔离；watcher 单 session 失败不影响其他；服务由 systemd/launchd 保活；节点断线指数退避自动重连。
- **兼容**：macOS arm64、Linux x64（glibc）为首要目标；Linux arm64 / macOS x64 次之；需要 docker/CI 交叉构建。
- **性能**：state 生成 + 注入在典型 1500~3000 条 cookie 下应在秒级完成；watcher 空轮询开销极低。
- **可观测**：统一 `--json` envelope `{ok,data,error}`；带时间戳日志；`doctor` 作为排错入口。

## 8. CLI 总览

```
abx init [--as <hub|node>] [--id <id>] [--listen <host:port>] [--advertise <host:port>]
         [--cookie-sync <source|sink|off>] [--dry-run]
abx uninstall [--dry-run]
abx sync [--source <source-id>] [--force] [--json]
abx cookie pull --node <uid|显示名> [--hub <HUB>] [--no-sync] [--json]
abx watch [--source <source-id>] [--interval <ms>] [--dry-run] [--json]
abx inject --session <name> | --cdp <url> | --all-managed [--source <source-id>] [--no-sync] [--dry-run] [--json]
abx cookie setup-keychain
abx skill show [--json]
abx hub [--id <id>] [--listen <host:port>] [--advertise <host:port>]
abx hub rename <new-id> | pending | approve <node-id> | revoke <node-id> | nodes
abx node [--id <id>] [--listen <host:port>] [--advertise <host:port>]
abx node rename <new-id>
abx node hub add <host:port> | list [--json] | remove <uid|name|address>
abx node peer list [--json] | add <name> <hub>/<node_id> [--send-cookie on|off] [--allow-chrome on|off]
abx node peer remove <name> | on <name> | off <name> | set <name> [--send-cookie on|off] [--allow-chrome on|off]
abx node chrome-access [all|allowlist]
abx connect --node <id> [--remote <port>] [--local <host:port>] [--hub <name|host:port>] [--once]
abx doctor [--json]
abx status [--json]

abw [--state node:<source-uid> | --profile node:<source-uid>] [--no-cookie-sync] [--strict-cookie-sync] [--session-scope <worktree|cwd|git-root|off>] [--cdp <port|url|node://[<hub>/]<id>[:port]>] [--auto-connect] [--pin-tab|--no-pin-tab] <agent-browser 参数...>
abw nodes [--hub <HUB>] [--all] [--json]
abw cookie-sources [--json]
abw skill install [--force] [--dry-run]
abw skill uninstall [--dry-run]
```

## 9. 里程碑

| 阶段 | 内容 |
| --- | --- |
| M0 | Rust 工程初始化与 harness 基建（fmt/clippy/test/CI/release/deny/nextest/coverage 等） |
| M1 | 核心纯逻辑：state 生成（sidecar → storageState）、配置、`abx sync` |
| M2 | CDP 注入 + `abx inject` + session 注册表 + `abx watch` |
| M3 | `abw` wrapper（参数注入、外部 Chrome 目标、注册表写入、解析 agent-browser；`--remote` 后续迁移为原生 `--cdp`） |
| M4 | `abx init`（macOS/Linux，LaunchAgent/systemd）；原托管的 `agentcookie` 包装已移除，现由内置 Chrome Cookie 读取器与 `abx cookie setup-keychain` 取代 |
| M5 | skill 安装、`doctor/status`（原 `abx remote` 已移除） |
| M6 | 文档、安装脚本、内部/公开推广材料、真实环境端到端验证 |
| v0.2 | 节点网络（hub/node/connect、`abw --cdp node://`、`abw nodes`/`abw cookie-sources`）与安全/可靠性加固（默认回环、端口白名单、中继身份校验、心跳/快速失败、限速限额）；统一 `[[node.peers]]`（`send_cookie`/`allow_chrome`）、`chrome_access` + hub 身份校验 + 一次性 grant；各机器一次 `abx init` 审批入网，cookie 同步经节点网络承载，移除旧 relay/remote/手工 token/cookie 独立角色与旧 `abx node cookie` |

## 10. 开放问题

1. **分发方式**：GitHub Releases 预编译二进制（推荐，配合 cargo-dist）+ 安装脚本 / Homebrew tap / `cargo install`？内网环境是否需要镜像源配置？
2. **agent-browser 获取**：`abw` 只解析已有的 agent-browser，还是 `abx init` 可以在缺失时引导安装（`npm i -g agent-browser` / `agent-browser install`）？
3. **Chrome Cookie 读取实现**：已决定整合进 abx（内置 `chrome_cookie` 模块，不再依赖/下载外部 agentcookie）；后续只需随 Chromium 加密格式变化维护兼容。
4. **skill 内容来源**：由 abx 内置并随 abx 发布（详见 ADR 0014）；不依赖 agent-browser 包结构，内容与 CLI 版本一致。
5. **配置格式**：TOML（Rust 生态常见）还是 JSON？
6. **watcher 注入策略细化**：sidecar 变化时对 managed session 是「全量重写 3000 条」还是「仅增量变化」？是否需要注入限流/去抖（例如 sidecar 5 秒内多次变化合并一次）？
7. **source 角色与读取方式**：已决定 macOS node 默认 `cookie_sync=source`，Linux node 默认仍为 `sink` 但可显式 `--cookie-sync source`；不安装独立 source 守护进程或写 `source.yaml`，`abx init` 只配置角色，由 `abx node` 内置 worker 调用内置 Chrome Cookie 读取器产出快照并经节点网络加密推送（见 ADR 0016 / 0029 / 0030）。

### 10.1 决策结论（v0.1 已实现）

1. **分发**：npm 主包 `abx-cli` + 4 个平台子包（`scripts/publish-npm.sh`）；GitHub Release 提供 `abx-<tag>-<platform>.tar.gz` 与 sha256。各机器独立安装 `npm install -g abx-cli`，执行 `abx init --as node`（默认角色）后用 `abx node hub add <host[:port]>` 连接 hub（可多个，自动发现显示名/uid），由 hub 审批入网。
2. **agent-browser 获取**：`abw` 只解析已有的 agent-browser（`ABX_AGENT_BROWSER` / 配置 / PATH）；缺失时提示 `npm i -g agent-browser`，不自动安装。
3. **Chrome Cookie 读取**：由 abx 内置 `chrome_cookie` 模块实现（SQLite 只读 + 平台化解密：macOS `v10` + `/usr/bin/security` 钥匙串授权，Linux `v10`/`v11` + Secret Service；DBSC 过滤），不再下载或依赖外部 `agentcookie` 二进制，不再使用 `ABX_AGENTCOOKIE*` 环境变量（设置时启动告警并忽略）；旧托管二进制与旧配置保留但不使用。
4. **skill 来源**：`abx skill show` 输出随 CLI 内置的 abx 自身 skill（`crates/abx/skills/abx/SKILL.md`，不安装）；`abw skill install` / `abx init` 按最初设计读取官方 agent-browser skill 生成改版并覆盖安装到 `~/.agents/skills/agent-browser/SKILL.md`（找不到官方包时用内置 stub）。
5. **配置格式**：TOML（`~/.config/abx/config.toml`）。
6. **watcher 注入策略**：sidecar mtime 变化时对活跃 managed session 全量分块 `Storage.setCookies`（每块 500 条）；watch 轮询间隔由 `watch.interval_ms` 控制（最小 500ms），不额外去抖。
7. **配对**：不再使用旧版 agentcookie 远程同步、`shared_secret` 或配对码；source 推送到 sink 时直接以节点网络 token 做应用层加密与认证，sink 信任自身配置的所有 token（支持多 hub 不同 token），token 轮换后 source/sink 自动使用配置中的最新值。
