# abx

[![npm version](https://img.shields.io/npm/v/abx-cli)](https://www.npmjs.com/package/abx-cli)

Agent Browser eXtension Kit：把一台机器上的 Chrome 登录态由 abx 内置的 Chrome Cookie 读取器在本机导出，经 abx 节点网络加密同步到其他机器，供 [agent-browser](https://github.com/vercel-labs/agent-browser) 复用；同时提供远程 Chrome、session 隔离与 skill 安装。

> 已实现 hub/node 节点网络、Cookie 同步、内置 Chrome Cookie 读取与钥匙串授权、远程 Chrome、节点说明与 `abw --cdp node://`；`just check` 全链路通过。
>
> 产品需求见 [docs/PRD.md](https://github.com/yinhangfeng/abx/blob/main/docs/PRD.md)，实现契约与架构见 [docs/DESIGN.md](https://github.com/yinhangfeng/abx/blob/main/docs/DESIGN.md)，开发计划见 [docs/DEV_PLAN.md](https://github.com/yinhangfeng/abx/blob/main/docs/DEV_PLAN.md)，决策记录见 [docs/adr/](https://github.com/yinhangfeng/abx/tree/main/docs/adr)，开发约定见 [AGENTS.md](https://github.com/yinhangfeng/abx/blob/main/AGENTS.md)。

## 两个命令

| 命令 | 作用 |
| --- | --- |
| `abx` | 初始化、hub/node、connect、sync/watch/inject、cookie pull、cookie setup-keychain、skill、doctor/status、uninstall |
| `abw` | agent-browser wrapper：`--state node:` / `--profile node:` / `--cdp node://` / `--session-scope`，其余参数原样透传 |

`abw` 省略节点选择器时**不会**自动注入任何远端 Cookie；同机 Chrome 登录态使用 agent-browser 原生 `--profile <name|path>`，或 `--cdp <port|url>` / `--auto-connect` 连接已有 Chrome。

## 快速开始

### 安装

npm：

```bash
npm install -g abx-cli
npm install -g agent-browser

abx --version
abw --version
```

> `abx-cli` 的 `latest` 指向最新正式版（见顶部 npm badge）；如需预发布版本可显式使用 `@alpha`。`abx` 与 `abw` 由同一个安装包提供；`abx init` 不再负责安装 `abw`，只初始化本机配置、服务与 skill，`abx doctor` 会检查 PATH 中实际命中的版本。若所用镜像尚未同步平台包，给安装命令追加 `--registry=https://registry.npmjs.org`。

Cargo：

```bash
cargo install abx --locked
```

需要 Rust 1.89+（edition 2024）与 C 编译器（构建 bundled rusqlite）。Chrome Cookie source 支持装有本机 Google Chrome 默认 profile 的 macOS 与 Linux 机器（Linux 默认仍是 sink，需显式 `--cookie-sync source`；Linux v11 依赖已解锁的 Secret Service，KDE KWallet 暂不支持）；abx 已内置读取与解密实现，不再下载或调用外部 `agentcookie` 二进制。

从源码构建：`cargo build --release --workspace`，产物为 `target/release/abx` 与 `target/release/abw`。

### 1. 初始化 hub

在固定地址机器（通常是 Linux 服务器）执行：

```bash
abx init --as hub --description "固定 hub：审批与 cookie sink"
# 默认监听 0.0.0.0:7940，默认 cookie_sync=sink，并安装 abx-hub 服务
```

可选覆盖：`--id hub-1 --listen 0.0.0.0:7940 --advertise 10.66.0.5:7940 --description "..."`。
说明是短文本（最多 200 字，不能换行），会随节点注册同步到 hub，供 agent 在选择 Cookie source 时参考。

### 2. 初始化 node 并连接 hub

Linux sink 节点：

```bash
abx init --as node --description "Linux sink：接收 Mac 的 Figma cookie"
abx node hub add 10.66.0.5
# 默认 cookie_sync=sink，安装 abx-node / abx-watch 服务
```

macOS source 节点：

```bash
abx init --as node --description "Mac 工作机：Figma / Slack / GitHub"
abx node hub add 10.66.0.5
abx node peer list                       # 查看自动创建的 hub peer
abx node peer set <hub-name> --send-cookie on
# 交互终端首次开启会触发一次钥匙串授权；非交互终端或提前授权可运行 abx cookie setup-keychain
```

Linux 也可作为 source（Linux node 默认是 sink，需要显式指定）：

```bash
abx init --as node --cookie-sync source --description "Linux 工作机：Figma / Slack / GitHub"
abx node hub add 10.66.0.5
abx node peer list
abx node peer set <hub-name> --send-cookie on
# 可选：运行 abx cookie setup-keychain 验证导出（Linux 无需登录密码）
```

Linux source 读取 `$XDG_CONFIG_HOME/google-chrome/Default/Cookies`（未设置或非绝对路径时回落 `~/.config/google-chrome/Default/Cookies`）：`v10`/basic Cookie 使用 `peanuts` 派生密钥，不依赖 keyring；`v11` Cookie 使用 Secret Service（GNOME Keyring/libsecret，需已解锁）保存的 Safe Storage 密钥。KDE KWallet 暂不支持。

说明可随时用 `abx node describe "..."` 修改、`abx node describe` 查看、`abx node describe --clear` 清空；保存后会自动重启本机 `abx-node` / `abx-hub` 以广播新说明。省略 `--description` 时保留原值。

`abx init` 与“连接哪个 hub”是解耦的：先初始化本机，再用 `abx node hub add` 连接一个或多个 hub。

### 3. 在 hub 上批准节点

```bash
abx hub pending
abx hub approve <node-id>
abx hub nodes
```

批准后节点会自动拿到网络 token 并上线，不需要手工分发 token。`abx hub revoke <node-id>` 会吊销节点并轮换共享 token，其他已批准节点会自动用 `node_key` 重新获取新 token。

### 4. 使用

在 sink 节点先查看节点及其说明，判断该用哪个 source：

```bash
abw nodes                     # DESCRIPTION 列是节点自述；COOKIE 列表示 sink 上是否有快照
abw nodes --all               # 同时查看离线/未授权节点
abw cookie-sources            # 只看 sink 上已有的 source uid 与快照时间
```

一次性使用某个远端 source 的 Cookie 快照（uid 从 `abw nodes` / `abw cookie-sources` 获取）：

```bash
abw --state node:<source-uid> --session-scope worktree open https://example.com
```

使用持久托管 profile（启动前自动 bootstrap，运行中持续更新）：

```bash
abw --profile node:<source-uid> --session-scope worktree open https://example.com
```

远程使用任意节点的 Chrome：

```bash
abw nodes
abw --cdp node://<node-id> open https://example.com
```

## 它怎么工作

```text
Chrome(source) → abx 内置 Chrome Cookie 读取器 → abx node ──加密节点隧道──▶ sink :9998
                                                              │
                                                              ▼
                                      ~/.agentcookie/sources/<uid>/cookies-plain.db
                                                              │
                                                     abx sync / abx watch
                                                              │
                                                              ▼
                                                    abw --state / --profile
```

1. source 节点的 `abx node` 监听 Chrome Cookies 变化，用 abx 内置读取器解密并导出快照（无需外部二进制）。
2. 快照用节点网络 token 做应用层加密与 HMAC 认证，经节点隧道推送到 sink 的 `abx`（`127.0.0.1:9998`）。
3. sink 按 source 稳定 uid 保存 sidecar；`abx sync` 生成 storageState，`abx watch` 给活跃 session 增量注入。
4. `abw` 消费 state/profile；`abw --cdp node://` 则通过同一节点网络连接远端 Chrome。

hub 负责审批、节点发现和直连失败时的中继；它默认同时是 cookie sink，因此也会按普通 sink 规则接收并保存快照。

## 核心概念

| 概念 | 说明 |
| --- | --- |
| hub | 固定地址节点：审批入网、`Lookup`、直连失败时中继；本身也是一等 node，默认同时是 cookie sink |
| node | 主动连接 hub 的机器，可同时连接多个 hub |
| source / sink | source 在本机导出 Chrome Cookie；sink 接收并按 source uid 保存 sidecar |
| peer | 本机资源授权表：`send_cookie` 控制出站推送，`allow_chrome` 控制入站 Chrome 访问 |
| 节点说明 | `[node].description`，随注册同步到 hub；`abw nodes` / `abx hub nodes` 展示，帮助 agent 选择 Cookie source |
| `--state node:<uid>` | 一次性注入该 source 的 state 快照，路径固定为 `~/.cache/abx/states/<uid>.json` |
| `--profile node:<uid>` | 持久托管 Chrome profile：`~/.local/share/abx/profiles/node/<uid>`，启动前 bootstrap，运行中增量更新 |
| `--cdp node://...` | 经节点网络连接远端 Chrome；与 Cookie 参数、`--auto-connect` 互斥 |
| `--session-scope` | 按 `worktree` / `cwd` / `git-root` 自动隔离 agent-browser session |

## 节点网络

![abx 节点网络架构：每台机器都是 node，Hub 也是普通 node 并可承担任意角色；节点通过控制长连接接入 Hub，Source 将加密 Cookie 快照推送到 Sink，任意节点可访问远端 Chrome](docs/assets/node-network-architecture.svg)

每台机器都是 node，其中一个固定地址节点作为 hub。节点主动连接 hub；连接目标节点时优先直连其公告地址，失败自动经 hub 中继，不依赖 SSH 反向隧道。

| 角色 | 默认监听 | 默认 cookie_sync | 常驻服务 |
| --- | --- | --- | --- |
| `hub` | `0.0.0.0:7940` | `sink` | `abx-hub`（sink 时另有 `abx-watch`） |
| `node`（Linux） | `127.0.0.1:7940` | `sink`（可显式 `--cookie-sync source`） | `abx-node` + `abx-watch` |
| `node`（macOS） | `127.0.0.1:7940` | `source` | `abx-node` |

- `abx init --as hub|node` 负责本机角色与服务；`abx node hub add <host[:port]>` 只负责连接 hub，不授予 Cookie 推送权限。
- hub 本身也是完整 node：本机无需第二套配置即可 `abw nodes` / `abw --cdp node://` / `abx connect --node`；`abx hub` 启动时会补齐 `role = "hub"` 与 `node_key`，保留 token、peers 和已有审批记录。
- 节点身份由 `node_key` 派生稳定 `uid`，`[node].id` 只是可改的显示名；改名不影响密钥、审批与已有连接。旧配置/注册表按 `node_key`/密钥摘要自动绑定 uid；旧 `[[node.cookie_targets]]` 在读取时迁移为 `[[node.peers]]`（`send_cookie = true`），旧 `abx node cookie` 命令已移除。
- 每个节点可配置一段 `[node].description`（`abx init --description` 或 `abx node describe`），随 `Enroll` / `Register` 同步到 hub 注册表；hub 自身说明从本机配置实时读取。`abw nodes`、`abx hub nodes`、`abx hub pending` 会展示说明，离线节点也能看到最后一次登记的说明。说明只用于展示和选择，不改变 `send_cookie` / `allow_chrome` 授权。
- 默认 node 只监听回环；跨机直连需显式 `--listen 0.0.0.0:7940` 或配置 `[node].listen`。即使只监听回环，也能经 hub 中继访问。
- 目标端口默认只允许 `remote.port`（默认 9222）与 cookie sink 的 9998；其他端口需在 `[node].allowed_ports` 中显式列出。
- `abx connect --node <id> [--remote <port>] [--local <host:port>]` 可手工验证隧道；`--local` 缺省 `127.0.0.1:0`，由系统分配并打印实际地址。

## Cookie 同步

- source 节点由 `abx node` / `abx hub` 内置 worker 监听 Chrome Cookies 父目录（`Cookies` / `-wal` / `-journal` / `-shm`），500ms debounce 后导出；启动立即推送一次，之后 30 秒最小推送间隔、30 秒 baseline。
- watcher 失败时降级为 3 秒轮询；每个目标的失败按 30s → 60s → … → 30m 退避。
- sink 按 source uid 原子写入 `~/.agentcookie/sources/<uid>/cookies-plain.db`（0600；目录名沿用旧 `agentcookie` 前缀以兼容已有快照）。首个成功推送的 source 记录为 `~/.agentcookie/sources/default`，但 **`abw` 从不隐式使用默认 source**；只有未指定 `--source` 的 `abx sync` / `abx watch` / `abx inject` 会用到它。
- `send_cookie` 是出站授权，决定本机是否向该 peer 推送 Cookie；`allow_chrome` 是入站授权，决定是否允许该 peer 连接本机 Chrome（仅在 `chrome_access = "allowlist"` 时生效）。
- 用 `abx node peer list|add|set|on|off|remove` 管理。新增对端：`abx node peer add <name> <hub>/<node_id> --send-cookie on`，会经 hub `Lookup` 绑定目标稳定 uid；关闭：`abx node peer set <name> --send-cookie off`。
- `abx sync [--source <uid>] [--force]` 生成 state；`abx watch` 常驻监听 sidecar 变化并增量注入；`abx inject` 手动注入一次；`abx cookie pull --node <uid|显示名>` 让 source 主动补推一次快照。
- `abw --state node:<uid>` 使用一次性 state；`abw --profile node:<uid>` 使用持久托管 profile。二者互斥，省略节点选择器时不注入任何远端 Cookie。
- 选择 source 前先跑 `abw nodes`：`DESCRIPTION` 看节点用途，`COOKIE` 看 sink 上是否有快照；`--json` 返回完整说明。`abw cookie-sources` 仍只反映本地已有快照，不额外访问 hub。
- 同一托管 profile 同时只允许一个活跃 session 占用；切换 profile/state 或改用外部目标前先 `close`，冲突退出 2。`--state` 也要求活跃 session 的来源可证明，无法确认时 fail-closed 退出 2。
- `--no-cookie-sync` 把 session 记为 disabled；`--strict-cookie-sync` 在刷新失败时退出 1。`ABX_COOKIE_MAX_AGE_SECS` 控制 `abw` 自动补拉的快照 TTL（默认 120 秒，0 表示每次启动都补拉）。
- `--cdp`（含 `node://`）/ `--auto-connect` 是外部 Chrome 目标，不能与任何 Cookie 参数或显式 `--state` 同时使用。`--remote` / `--node` 已移除，分别迁移到 `--cdp <port>` / `--cdp node://<id>[:port]`。

## 远程 Chrome

在目标机器 Chrome 打开 `chrome://inspect/#remote-debugging` 并开启「Allow remote debugging」，然后在任意节点执行：

```bash
abw nodes                                      # 查看可连接节点；--all 含离线/被拒绝，--json 输出详情
abw --cdp node://mac-1 open https://example.com
abw --cdp node://mac-1 --session s1 snapshot -i
abw --session s1 close
abw --cdp 9222 --pin-tab open https://example.com   # 本机原生 --cdp；需要固定 tab 时自行加 --pin-tab
```

Chrome 144+ 不再暴露 `/json/version`，而是在用户数据目录写入 `DevToolsActivePort`。`abw --cdp node://...` 会自动读取并把 `--cdp` 切到浏览器级 `ws://` 端点；自定义用户数据目录用 `ABX_CHROME_USER_DATA_DIR` 指定。目标 Chrome 可能弹出远程调试授权框，需要在目标机器上点「允许」。

同一 `--session` 经 `abw --cdp node://...` 访问同一目标时，首次命令启动常驻本地转发器（仅监听 `127.0.0.1`），后续命令复用同一端口和 CDP 端点；`abw --session <id> close` 会停止对应转发器。

转发器空闲 1 小时后自动退出（`ABX_FORWARD_IDLE_SECS` 可调，0 禁用）。元数据在 `~/.cache/abx/forwarders/`，不保存 token / `node_key`。

目标开启 `chrome_access = "allowlist"` 时，还需在目标节点的 `[[node.peers]]` 中允许来源，并设置 `allow_chrome = true`；hub 自身以 `node_id = "hub"` 表示。

## Session 隔离

`--session-scope` 也可用 `ABX_SESSION_SCOPE` 设置：

| 取值 | 行为 |
| --- | --- |
| `worktree` | 按 git worktree 隔离（推荐） |
| `cwd` | 按当前目录隔离 |
| `git-root` | 按 git 仓库根目录隔离 |
| `off` | 关闭自动隔离，使用默认 session |

推导失败或返回非法 id 时会告警并回退默认 session。`--cdp` / `--no-cookie-sync` 下同样套用隔离，但分别注册为 external / disabled，不刷新或注入 Cookie。

## 诊断

- `abx doctor [--json]`：检查配置、agent-browser、内置 Chrome Cookie 读取环境（仅 source，检查项 `chrome-cookies`）、source 授权状态（`cookie-source`）、sidecar/state、session 注册表、服务、节点与 skill；升级后或链路异常时先跑它。
- `abx status [--json]`：汇总快照时间与数量、可用 source、默认 source、managed session、最后注入时间、node（含 `node.description`）与 skill 状态。
- `abx skill show [--json]`：只读输出内置的 abx 自身 skill，不落盘、不安装。

## 命令速查

```bash
# 初始化与节点网络
abx init [--as hub|node] [--id <id>] [--description <text>] [--listen <host:port>]
         [--advertise <host:port>] [--cookie-sync source|sink|off] [--dry-run]
abx hub [--id <id>] [--listen <host:port>] [--advertise <host:port>]
abx hub pending | approve <node-id> | revoke <node-id> | nodes
abx node [--id <id>] [--listen <host:port>] [--advertise <host:port>]
abx node hub add <host[:port]> | list [--json] | remove <uid|name|address>
abx node rename <new-id> | hub rename <new-id>
abx node describe [<text>] [--clear]
abx node peer list [--json] | add | remove | on | off | set
abx node chrome-access [all|allowlist]
abx connect --node <id> [--remote <port>] [--local <host:port>] [--hub <name|host:port>] [--once]

# Cookie 同步与 session
abx sync [--source <source-id>] [--force] [--json]
abx watch [--source <source-id>] [--interval <ms>] [--dry-run] [--json]
abx inject --session <name> | --cdp <url> | --all-managed [--source <source-id>] [--no-sync] [--dry-run] [--json]
abx cookie pull --node <uid|显示名> [--hub <HUB>] [--no-sync] [--json]
abx cookie setup-keychain
abx skill show [--json]
abx doctor [--json]
abx status [--json]
abx uninstall [--dry-run]

# abw
abw [--state node:<source-uid> | --profile node:<source-uid>] [--no-cookie-sync] [--strict-cookie-sync]
    [--session-scope worktree|cwd|git-root|off] [--cdp <port|url|node://[<hub>/]<id>[:port]>]
    [--auto-connect] [--pin-tab|--no-pin-tab] <agent-browser 参数...>
abw nodes [--hub <HUB>] [--all] [--json]
abw cookie-sources [--json]
abw skill install [--force] [--dry-run]
abw skill uninstall [--dry-run]
```

所有支持 `--json` 的命令统一输出 envelope：成功 `{ "ok": true, "data": ... }`；失败时 `abx` 用 `{ "ok": false, "error": "..." }`，`abw nodes` / `abw cookie-sources` 用 `{ "ok": false, "data": ..., "errors": [...] }`。

## 配置与环境变量

配置文件默认 `~/.config/abx/config.toml`（`ABX_CONFIG` 可覆盖），`abx init` 首次生成带注释的默认值。常用字段：

```toml
[watch]
interval_ms = 5000

[remote]
port = 9222

[cookie]
max = 3000

[node]
# id = "mac-1"
# description = "Mac 工作机：Figma / Slack"   # 最多 200 字，不能换行
listen = "127.0.0.1:7940"   # 跨机直连改为 0.0.0.0:7940
# advertise = "192.168.1.10:7940"
# role = "hub"
# uid = "u..."          # 由 node_key 派生，通常无需手写
# node_key = "..."      # init 自动生成，不打印
network_token = ""      # hub 角色自身使用；node 的 token 在 [[node.hubs]]
chrome_access = "all"   # all | allowlist
# allowed_ports = [9223]

# [[node.hubs]]
# uid = "u..."
# name = "win11"
# address = "10.66.0.5:7940"
# network_token = ""

# [[node.peers]]
# name = "win11"
# hub = "u..."
# node_id = "hub"
# node_uid = "u..."
# enabled = true
# send_cookie = false
# allow_chrome = false
```

常用环境变量：

| 变量 | 用途 |
| --- | --- |
| `ABX_CONFIG` | 配置文件路径 |
| `ABX_CACHE_DIR` | 缓存目录（sessions 注册表、state 默认位置等），默认 `~/.cache/abx` |
| `ABX_WATCH_INTERVAL_MS` | `abx watch` 轮询间隔（毫秒），覆盖 `[watch].interval_ms` |
| `ABX_STATE_PATH` / `ABX_SIDECAR_DB` | state / sidecar 路径覆盖 |
| `ABX_AGENT_BROWSER` | agent-browser 可执行文件路径 |
| `ABX_REMOTE_PORT` | 默认远程调试端口 |
| `ABX_CHROME_USER_DATA_DIR` | 自定义 Chrome 用户数据目录（读取 `DevToolsActivePort`） |
| `ABX_COOKIE_MAX_AGE_SECS` | `abw` 自动补拉的快照 TTL，默认 120 秒，0 表示每次都补拉 |
| `ABX_COOKIE_DEBOUNCE_MS` / `ABX_COOKIE_MIN_PUSH_SECS` / `ABX_COOKIE_BASELINE_SECS` / `ABX_COOKIE_FALLBACK_SECS` | source watcher 的 debounce / 最小推送间隔 / baseline / fallback |
| `ABX_SESSION_SCOPE` | 默认 session 隔离策略 |
| `ABX_FORWARD_IDLE_SECS` | `abw --cdp node://` 转发器空闲回收，默认 3600 秒，0 禁用 |
| `ABX_DATA_DIR` | 托管 profile 的 data 目录 |
| `ABX_NODE_ID` / `ABX_NODE_LISTEN` / `ABX_NODE_ADVERTISE` | node 默认 id / 监听 / 公告地址 |
| `AGENT_BROWSER_SESSION` / `AGENT_BROWSER_STATE` | 透传给 agent-browser |

优先级：CLI > 环境变量 > 配置/角色 > 默认值。`ABX_COOKIE_SOURCE` 已移除（设置后退出码 2，并提示改用 `abw --state node:<uid>` / `--profile node:<uid>`）；`ABX_NO_COOKIE_SYNC` 也已移除（只提示一次，不再影响行为）。节点网络 token / `node_key` 不提供手工环境变量覆盖。

## 安全边界

- 节点控制协议与转发连接使用明文 TCP，**没有 TLS**。只应在可信局域网、WireGuard、Tailscale 或 SSH 隧道内使用，不要把 7940 暴露到公网。
- Cookie 快照在应用层加密并做 HMAC 认证；`node_key` 与 `network_token` 只保存在 0600 配置文件中，不打印到日志、状态或报错。
- `send_cookie` 控制出站推送；`allow_chrome` 控制入站 Chrome 访问（仅 `chrome_access = "allowlist"` 时生效）。sink 不按来源节点做白名单：是否推送由 source 的 `send_cookie` 决定。
- hub 审批注册表只保存 `node_key` 的 SHA-256 摘要；并发连接上限 256，同一 IP 60 秒内鉴权失败 10 次封禁 30 秒。
- state / sidecar / 注册表的 0600 / 0700 加固仅在 Unix 生效；Windows 依赖用户目录默认 ACL。
- `abx uninstall` 只删除带 `# managed by abx` 标记的配置和服务，保留用户自行修改的文件。

## 排错

- **升级后先跑 `abx doctor`**：核对 PATH 中实际命中的 `abw` 及版本。早期 alpha 版本不会删除旧的 `~/.local/bin/abw`；用 `which -a abw` 检查所有入口，删掉旧副本或调整 PATH，不要直接覆盖来源不明的程序。
- **`service` warn**：容器/WSL 可能没有 systemd user bus；按提示手工执行 `systemctl --user daemon-reload` 和 `enable --now`。unit 内 PATH 是通用默认值，agent-browser 装在 nvm 等目录时需改 `Environment=PATH=...` 或设置 `ABX_AGENT_BROWSER`。
- **`abx cookie setup-keychain` 平台差异**：macOS 会提示一次登录密码为 `Chrome Safe Storage` 设置 partition 并验证导出；Linux 不输入密码，直接验证当前 Secret Service/keyring 可读并执行一次导出。Chrome Cookie source 支持 macOS 与 Linux（Linux node 默认是 sink，需 `abx init --cookie-sync source` 显式开启）；hub/sink 节点不需要读取本机 Chrome Cookie。
- **`chrome-cookies` / `cookie-source` warn**：确认 source 是 macOS 或 Linux、已安装 Google Chrome 且存在默认 profile 的 Cookies 数据库；若 `cookieSourceState.status` 为 `needs_authorization`，macOS 在交互终端运行 `abx cookie setup-keychain` 输入登录密码；Linux 先解锁桌面会话的 GNOME Keyring/libsecret（KDE KWallet 暂不支持）；解锁后后台会自动重试，也可运行 `abx cookie setup-keychain`（无需密码）立即验证，成功后状态写回 `ok`，无需重启服务。
- **`abx agentcookie` 已移除**：`abx` 已内置 Chrome Cookie 读取器；旧 `abx agentcookie setup` / `wizard set-keychain-access` 仅保留为弃用兼容别名，会提示改用 `abx cookie setup-keychain`；旧的 `ABX_AGENTCOOKIE*` 环境变量会被忽略并打印弃用告警。
- **内置读取器已知限制**：只读取 Google Chrome 默认 profile 的 `Default/Cookies`（macOS `~/Library/Application Support/...`、Linux `$XDG_CONFIG_HOME/google-chrome/...`，默认 `~/.config/google-chrome/...`；`immutable=1` 只读打开，不读未 checkpoint 的 WAL）；单条 Cookie 解密失败会跳过并告警，不影响其余条目；macOS 授权通过 `/usr/bin/security` CLI 传递密码，进程列表短暂可见；Linux v11 依赖 Secret Service（GNOME Keyring/libsecret），KDE KWallet 暂不支持，v10/basic 无需 keyring。请只在可信本机运行。
- **登录态没同步**：确认 source 的 `abx-node` 在跑、`abx node peer list` 中 `enabled=on` 且 `send_cookie=on`、hub token 已配置；确认 sink 的 `cookie_sync="sink"` 且 `abx-watch` active。
- **确认快照与补推**：用 `abx status` / `abw cookie-sources` 查看快照时间，用 `abx cookie pull --node <uid>` 让 source 补推。
- **`abw --cdp node://...` 连不上**：先 `abw nodes --all` 看在线/允许/Chrome 监听/原因；确认节点已审批、目标 Chrome 已开启远程调试。Chrome 144+ 可能需要在目标机器点「允许」。多 hub 时用 `--cdp node://<hub>/<id>` 指定路由。
- **同机 Chrome 登录态没进新浏览器**：用 agent-browser 原生 `--profile <name|path>`（如 `abw --profile Default --session local1 open <url>`）；不要误写成 `--profile node:<uid>`，后者是远端托管 profile。`--cdp` / `--auto-connect` 连接已有 Chrome，不会注入 Cookie。
- **站点 403 / 被识别为 HeadlessChrome**：`abw eval "navigator.userAgent"` 确认 UA；必要时 `close` 后带 `--user-agent "Mozilla/5.0 ... Chrome/... Safari/537.36"` 重开。先确认 PATH 中的 `abw` 是当前版本（`abx doctor`），旧副本会继续用旧 UA 和旧逻辑。
- **哪些站点无法同步**：只同步 Cookie，不含 localStorage / IndexedDB；DBSC 绑定会话（如 Google）复制 Cookie 无效。
- **skill 怎么装**：`abx skill show` 只读输出内置 skill；`abw skill install` 才会写入 `~/.agents/skills/agent-browser/SKILL.md`（旧文件会备份），`abx init` 会自动执行同一安装。

## 本地开发与发布

```bash
just check        # fmt-check → clippy → doc → nextest → doctest → deny → typos → taplo
just test         # cargo nextest run --workspace --all-features
just lint
```

当前测试 398 个（`abx-core` 81、`abx` lib 220、`abx` bin 2、CLI 集成 93、uid 边界 2）。npm 打包演练（无需登录，仅 dry-run）：

```bash
cd npm/abx-cli && npm pack --dry-run
bash scripts/publish-npm.sh <version> /path/to/fake-dist --dry-run
bash scripts/publish-cargo.sh --dry-run
```

发布流程（`.github/workflows/release.yml`）：

1. 打 `vX.Y.Z` tag。
2. 四平台构建，上传 GitHub Release 资产。
3. `scripts/publish-npm.sh` 发布 4 个平台子包与主包 `abx-cli`。npm 使用 GitHub Actions OIDC Trusted Publisher，无需 `NPM_TOKEN`；正式版本写入 `latest`；预发布版本自动使用 `alpha` / `beta` / `rc` dist-tag，不覆盖 `latest`。
4. `scripts/publish-cargo.sh` 按依赖顺序发布 `abx-core` 与 `abx` 到 crates.io；配置 `CARGO_REGISTRY_TOKEN` 时执行。
