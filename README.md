# abx

Agent Browser eXtension Kit — 把 Mac Chrome 的登录态由 [agentcookie](https://github.com/mvanhorn/agentcookie) 在本机读取导出，再经 abx 节点网络加密推送到远端 sink 节点，供 [agent-browser](https://github.com/vercel-labs/agent-browser) 复用，并提供节点网络、远程 Chrome、多 session、按需注入与 skill 安装。

> 状态：**v0.2 节点网络已实现**：hub/node 审批入网、cookie 同步与远程 Chrome 统一走节点网络，全部 CLI 子命令与 `abw --cdp node://` 已实现，校验链（fmt / clippy / rustdoc / test）通过。后续方向见 [docs/DEV_PLAN.md](docs/DEV_PLAN.md)。
>
> 产品需求见 [docs/PRD.md](docs/PRD.md)，实现契约与架构见 [docs/DESIGN.md](docs/DESIGN.md)，开发计划见 [docs/DEV_PLAN.md](docs/DEV_PLAN.md)，决策记录见 [docs/adr/](docs/adr/)，开发约定见 [AGENTS.md](AGENTS.md)。

## 两个命令

- `abx`：初始化、sync、watch、inject、节点网络（hub/node/connect）、agentcookie 包装、skill 安装、doctor/status
- `abw`：agent-browser wrapper（`--state node:<source-uid>` 刷新并一次性注入该远端 source 的 `--state` 快照；`--profile node:<source-uid>` 使用自动创建、持久化并随远端快照自动更新的托管 Chrome profile（`~/.local/share/abx/profiles/node/<uid>`）；省略时不注入任何远端 Cookie；可 `--no-cookie-sync` 显式关闭。同机 Chrome 登录态用 agent-browser 原生 `--profile <name|path>`（`abw` 原样透传，与 `node:` 命名空间互斥）、`--cdp <port|url>`/`--auto-connect`；`--cdp node://[<hub>/]<id>[:port]` 经节点网络连接任意节点的 Chrome（同一外部目标语义；`--remote`/`--node` 已移除）；`--session-scope <worktree|cwd|git-root|off>` 自动按作用域生成 session（如 `worktree` 按 git worktree 隔离））

## 工作原理

```
Mac（node + cookie source）                          hub / Linux 节点（cookie sink）
┌──────────────────────────────┐                  ┌──────────────────────────────────────┐
│ Chrome（常用 profile）        │                  │ abx node/hub：abx 内置 sink :9998     │
│   └ agentcookie export（本机） │  节点网络隧道     │   └ 按 source 保存 sidecar：           │
│   └ abx node source worker    │ ───────────────▶ │       ~/.agentcookie/sources/<id>/     │
│       （快照变化时推送）        │  加密 CookieEnvelope│     cookies-plain.db（首个为默认）    │
└──────────────────────────────┘                  │ abx sync   → ~/.cache/abx/state.json  │
┌──────────────────────────────┐   节点网络隧道    │ abx watch  → 给活跃 managed session    │
│ Chrome 调试端口 9222（可选）   │ ◀──────────────▶ │             增量注入 CDP cookie       │
└──────────────────────────────┘  abw --cdp node://…  └──────────────────────────────────────┘
```

- 各机器各执行一次 `abx init`：hub 自动生成内部网络 token 与自身 `node_key`（hub 也是一等 node，可直接作为客户端访问其他节点），node 本地生成 `node_key` 并安装服务；之后用 `abx node hub add <host[:port]>` 单独连接一个或多个 hub（初始化与连接解耦，无需本地 hub 别名；CLI 会先握手读取 hub 当前显示名与稳定 uid），管理员在 hub 上 `abx hub approve <节点id>` 后自动上线，无需手工分发 token。
- **稳定 uid 与显示名分离**：节点/hub 的身份由 `node_key` 确定性派生的不可变 `uid` 标识，`[node].id` 只是可修改且网络内唯一的显示名。改显示名不影响已有密钥、hub 审批、token 与按 uid 绑定的连接；`abx node rename <new-id>` / `abx hub rename <new-id>` 可改显示名，`abx node hub add` 自动记录 hub uid，多个 hub 同名时用 uid 或地址消歧。旧配置/注册表按 `node_key`/密钥摘要自动绑定 uid，旧 hub 密钥盐沿用原本地名，不需要重新审批。
- cookie 同步与远程 Chrome 都复用节点网络：hub / Linux node 默认是 cookie sink，macOS node 默认是 cookie source。agentcookie 只在 source 本机被调用做 `export`，快照由 `abx node` 做应用层加密（SHA-256 密钥流 + HMAC-SHA256）后经节点隧道推给 sink 的 `abx`（`127.0.0.1:9998`），不再运行 agentcookie source/sink 守护进程，也不使用 `shared_secret` / `sink.yaml` / `source.yaml`。授权统一在一张 `[[node.peers]]` 表中配置：`send_cookie` 控制**本机是否向对端推送 cookie（出站，安全边界）**，`allow_chrome` 控制**是否允许对端连接本机 Chrome（入站，仅在 `chrome_access = "allowlist"` 时生效）**；用 `abx node peer list|add|set|on|off|remove` 管理（旧 `abx node cookie` 命令已移除）。远程 Chrome 直接用 `abw --cdp node://[<hub>/]<节点id>[:端口]`，不再需要 SSH 反向隧道；可用 `abw nodes` 查询可连节点；hub 本机无需额外 node 配置或服务，`abw nodes` / `abw --cdp node://` / `abx connect --node` 直接使用自连接身份（见 ADR 0019 / 0026）。
- sink 可为每个 source 保存独立 sidecar（`~/.agentcookie/sources/<source_uid>/cookies-plain.db`，source 以节点稳定 uid 上报），首个成功推送的 source 仍记录为 `~/.agentcookie/sources/default`（旧版显示名默认 source 在该 source 升级后首次推送时自动迁移为 uid），该默认指针只服务未指定 `--source` 的 `abx sync` / `abx watch` / `abx inject` 以及未记录 `cookieSource` 的旧 session，**`abw` 不会自动使用它**。多个 source 可同时推同一 sink，节点 Cookie 用 `node:` 命名空间显式选择：`abw --state node:<source_uid> ...` 一次性注入该 source 的 state 快照（始终使用稳定路径 `~/.cache/abx/states/<source_uid>.json`，不创建持久 profile）；`abw --profile node:<source_uid> ...` 使用该 source 的托管持久 Chrome profile（`<data_dir>/profiles/node/<source_uid>`，默认 `~/.local/share/abx/profiles/node/<source_uid>`，首次自动创建 0700，实际向 agent-browser 传 `--profile <路径>`，启动前用最新快照静默 bootstrap，运行中由 watcher 增量更新；远端同名 Cookie 覆盖本地，本地独有 Cookie 与非 Cookie 数据保留）；二者互斥，省略时不注入任何远端 Cookie，也不再默认使用首个/默认 source（普通命令不写注册表）。旧 `--cookie-source` 选项与 `ABX_COOKIE_SOURCE` 环境变量已移除（退出码 2 并提示迁移）；`default`、`@local` 与本机 `[node].id` 均不可作为节点 source。
- **同机 Chrome 登录态（不经 abx 复制）**：直接用 agent-browser 原生 `--profile <name|path>`（把本机 Chrome profile 复制到临时目录作为只读快照，支持独立 session；`abw` 原样透传，例如 `abw --profile Default --session my-task open <url>`；省略节点选择器时不注入远端 `--state`），或用 `abw --cdp <port|url>` / `--auto-connect` 连接运行中的 Chrome。原生 `--profile` 与 `--state node:` / `--profile node:` 互斥；`abw` 不再读取本机 Chrome 生成 state；`agentcookie export` 只用于 source 节点的后台跨节点推送。原生 `--profile` 是 agent-browser 的 profile 只读快照，不持续同步 Chrome 后续变化，也不能跨机器使用。DBSC 设备绑定登录态无法通过复制 Cookie 跨浏览器复用。
- sink 上 `abw --state node:<source-uid> ...` 会先用 `abx sync` 刷新该 source 的快照 state 并给新建受管 session 注入 `--state ~/.cache/abx/states/<source_uid>.json`（显式节点选择器始终使用稳定 uid 路径），启动新浏览器时传入；之后由 `abx watch` 在 sidecar 变化时给已注册的 managed session 增量注入。`abw --profile node:<source-uid> ...` 则使用托管 profile 目录 `<data_dir>/profiles/node/<source_uid>`：启动前用最新 state 静默执行 `state load` bootstrap，实际命令传入 `--profile <绝对路径>`；运行中 watcher 持续通过 CDP 注入新快照。profile 归属按活跃 session 校验：同一 session 复用同一 profile 不重复 bootstrap，另一活跃 session 不得占用同一 profile，切换 profile 或改用 `--state` 接管会被拒绝（退出码 2），仍在占用托管 profile 的活跃 session 也不能直接切到外部目标/原生 profile（先 close）；`--state` 同样要求活跃 session 的来源可证明（注册表无来源记录时拒绝，退出码 2）；无法确认活跃 session（`agent-browser session list` 失败）或注册表不可读时 fail-closed 退出 2，未指定 `--session` 时按默认 session `default` 记录归属。注意 `--profile node:` 的语义已从「一次性 `--state`」迁移为「持久托管 profile」，需要旧行为请改用 `--state node:<source-uid>`。默认 `abx watch` / `abx inject --all-managed` 扫描默认/旧分组与全部 source 分组并按每条 session 的 `cookieSource` 精确匹配注入；`--source <source_uid>` 仍保持单 source 模式。未指定节点选择器时不注入 state，也不改写注册表；普通命令只会清理“已有归属且确认已不活跃”的条目。
- `abw --no-cookie-sync` 禁用读取/刷新/注入并把 session 记为 disabled：session 活跃（或活跃状态未知）时保留已有 `cookieSource`/`profile`，之后在同一 session 再用 `--state`/`--profile node:<source-uid>` 即恢复 `cookieSync=true`（不再有“一次关闭永久 disabled”的问题）。它与节点选择器、`--strict-cookie-sync`、外部目标互斥；`ABX_NO_COOKIE_SYNC` 已移除，设置后只提示一次、不再影响行为。`--cdp`（含 `node://`）/ `--auto-connect` 是外部 Chrome 目标：最多选一种，不能与任何 Cookie 参数或显式 `--state` 同时使用（CLI 冲突退出码 2），不导出、不注入 Cookie，也不新起浏览器。`--pin-tab` / `--no-pin-tab` 是 agent-browser 原生选项，`abw` 不再自动注入也不再拦截，是否固定 tab 由使用者决定。`--remote` / `--node` 已移除，分别迁移到 `--cdp <port>`（或 `--auto-connect`）与 `--cdp node://<id>[:port]`。
- `abw nodes [--hub <HUB>] [--all] [--json]` 查看当前可连接的节点 Chrome（`--hub` 支持 uid、当前显示名或地址；默认仅 `online && allowed`；`--all` 展示离线/被拒绝节点及原因；`COOKIE` 列 / `cookieUpdatedAt` 字段显示该节点在 sink 上是否有快照及大约多久前同步）；`abw cookie-sources [--json]` 查看 sink 上可用 source（`SOURCE_UID` 列，供 `--state node:<source-uid>` / `--profile node:<source-uid>` 选择）与 `ABX_DEFAULT`（只影响未指定 `--source` 的 `abx sync/watch/inject` 及旧 session，abw 从不隐式使用）；`--json` 失败也输出 `{ok:false,errors:[...]}`（不再只写 stderr）；`abx node peer list [--json]` 查看 `send_cookie` / `allow_chrome` 配置（`nodeUid` 为稳定目标身份）。

## 节点网络（hub / node / connect）

每台机器都是节点，其中一个固定地址节点作为 `hub`（hub 自身也是普通节点，并且默认同时作为 cookie sink）；所有节点主动连接 hub 注册。连接目标节点时优先直连其公告地址，直连失败（NAT / 防火墙 / 不同网段）自动经 hub 中继，运行期不依赖 SSH。局域网或 WireGuard 虚拟网络下体验最佳。

```bash
# 1) 在固定地址节点（如 10.66.0.5）初始化 hub：
#    自动取主机名作 id、自动生成内部网络 token、默认监听 0.0.0.0:7940，并默认启用 cookie sink
abx init --as hub
# 可选覆盖：--id hub-1 --listen 0.0.0.0:7940 --advertise 10.66.0.5:7940

# 2) 在 Mac（或其他机器）本地初始化为 node：默认角色，无需 --hub；自动生成 node_key
abx init --as node
# 可选覆盖：--id mac-1 --listen 0.0.0.0:7940 --advertise 10.66.0.1:7940
# cookie 同步默认按平台自动选择：macOS node = source，Linux node = sink（可用 --cookie-sync source|sink|off 覆盖）

# 3) 单独连接 hub（可重复执行连接多个 hub）；只建立节点连接，不授予出站 cookie 权限
abx node hub add 10.66.0.5          # 端口可省略，默认 7940；自动发现 hub 显示名与 uid
# 等价：abx node hub add 10.66.0.5:7940
abx node hub list   # 显示 uid / 当前显示名 / 地址 / hasToken
abx node peer list  # 查看对端授权（默认自动创建 hub 自身 peer，名称取 hub 显示名，send_cookie=off、allow_chrome=off）
# 可选：abx node peer add n37 win11/n37 --send-cookie on   # 经 win11 向 n37 推送 cookie（Lookup 绑定 n37 uid）
# 可选：abx node peer set win11 --send-cookie off          # 停止后续推送；不撤回已发送的快照
# 改名：abx node rename mac-2 / abx hub rename win11-main（uid、密钥、审批与连接不变）
# 多个 hub 重名时：abx node hub list --json 查 uid 后用 uid 或地址选择/移除

# 4) 在 hub 机器上查看并批准新节点；批准后节点自动获取网络 token 并上线
abx hub pending
abx hub approve mac-1
abx hub nodes          # 查看全部登记节点（pending / approved / revoked）

# 5) 任意节点上：把远端节点的 Chrome 端口转发到本地
abx connect --node mac-1 --local 127.0.0.1:9222
abx connect --node mac-1 --remote 9222 --local 127.0.0.1:9223 --once

# 6) 任意节点上的 abw 直接连任意节点的 Chrome（为 session 启动常驻本地转发器，再展开为 --cdp <本地端口>；不自动加 --pin-tab）
# 同一 --session 复用同一 loopback 端口与 CDP 端点，close / close --all 时清理
abw nodes                                          # 查看当前可连接的节点 Chrome
abw --cdp node://mac-1 open https://example.com
abw --cdp node://mac-1:9333 --session s1 open https://example.com
abw --cdp node://win11/mac-1 open https://example.com   # 连接多个 hub 时用 <hub>/<node> 选择路由
```

- 配置在 `~/.config/abx/config.toml` 的 `[node]`：`uid`（由 `node_key` 自动派生的不可变稳定身份，可省略并自动补齐）/ `id`（可改名且网络内唯一的显示名）/ `role`（`hub|node`；旧配置缺省时按形态启动迁移）/ `listen` / `advertise` / `node_key`（hub 与 node 都有，用于入网与客户端来源身份）/ `network_token`（hub 角色自身 token）/ `cookie_sync` / `chrome_access`（`all|allowlist`，默认 `all`）/ `allowed_ports`，多个 `[[node.hubs]]`（`uid` / `name` 显示名快照 / `key_salt` 旧配置密钥盐 / `address` / `network_token`，仅普通 node 使用）以及统一的对端表 `[[node.peers]]`（`name` / `hub`（hub uid）/ `node_id`（目标显示名）/ `node_uid`（目标稳定 uid）/ `enabled` / `send_cookie` / `allow_chrome`）。`[[node.peers]]` 是本机资源授权表（出站 `send_cookie`、入站 `allow_chrome`，路由按 `hub` uid 与目标 `node_uid` 绑定，`node_id = "hub"` 表示 hub 自身），不是路由表；`[[node.hubs]]` 才是普通 node 的上游路由。旧 `[[node.cookie_targets]]` 配置在读取时自动迁移为 `[[node.peers]]`（`send_cookie = true`），旧 `abx node cookie` 命令已移除。`abx init --as hub|node` 会写入 `role` 并安装常驻服务（macOS LaunchAgent，Linux systemd user unit：`abx-hub.service` / `abx-node.service`；sink 额外安装 `abx-watch.service` / `com.yinhangfeng.abx-watch`）。
- **免 token 审批入网**：`abx init --as node` 在本地用 CSPRNG 生成 `node_key`（不打印、不回显），node 启动后自动向 hub 发送 `Enroll` 申请；hub 把申请记入 `~/.local/share/abx/hub-nodes.json`（0600，仅保存密钥 SHA-256 摘要）并保持 `pending`。在 hub 执行 `abx hub approve <节点id>` 后，节点下次重试自动拿到网络 token 并原子写回对应 `[[node.hubs]].network_token`，随后正常上线（每个 hub 使用从 `node_key` 独立派生的申请密钥与独立 token）。hub 首次初始化自动生成 32 字节随机网络 token（只保存在 0600 配置，不打印）；未登记/未批准的节点即使拿到共享 token 也不能注册。`abx hub revoke <节点id>` 会吊销节点（拒绝重新入网/注册，在线连接 5 秒内断开）并轮换共享 token，其他已批准节点会自动用 `node_key` 重新获取新 token。
- **cookie 同步统一到节点网络（abx 原生加密传输）**：hub 与 Linux node 默认 `cookie_sync = "sink"`，由 `abx hub` / `abx node` 自身在 `127.0.0.1:9998` 提供 sink 服务并安装 `abx watch`；macOS node 默认 `cookie_sync = "source"`，`abx init` 仅确保本机 agentcookie 二进制与 `~/.config/agentcookie/blocklist.yaml`，不生成任何 agentcookie source/sink 配置或服务。同步关系统一由 `[[node.peers]]` 表达：每条 peer 有唯一名称、所属 hub、目标 `node_id`（`hub` 表示 hub 自身）、`enabled`、`send_cookie`（本机是否向该对端推送 cookie）与 `allow_chrome`（是否允许该对端连接本机 Chrome）。`abx node hub add` 创建指向 hub 自身的 peer，但不授权推送 cookie；已有 peer 的授权在升级时保持不变；用 `abx node peer list|add|set|on|off|remove` 管理。source 的 `abx node` 常驻进程用 `notify` 监听 Chrome Cookies 父目录（`Cookies` / `-wal` / `-journal` / `-shm`），500ms debounce 后调用 `agentcookie export` 导出完整快照，对每个 `enabled && send_cookie` 的对端经节点网络隧道推送到目标节点 9998 端口；启动立即推一次，之后 30 秒最小推送间隔 + 30 秒 baseline（DB 签名 = 四个文件 mtime + size + 首尾 4 KiB 采样哈希；baseline/fallback 等自动路径统一受最小间隔约束），watcher 不可用时降级 3 秒轮询，运行中的 watcher 每 5 分钟重建一次以防 FSEvents/inotify 静默失效，每个目标失败按 30s→60s→…→30m 退避；推送先按 hub 节点网络 token 做 SHA-256 密钥流加密与 HMAC-SHA256 认证，sink 依次用自身 `network_token` 和各 `[[node.hubs]].network_token` 校验，因此同一 sink 可接受来自多个不同 token hub 的 source（ADR 0027）。macOS Keychain 未授权导致导出失败时，source 会把 `~/.cache/abx/cookie-source-state.json` 写为 `needs_authorization` 并暂停后台导出（避免反复触发系统授权弹窗）；在 macOS 交互终端首次执行 `abx node peer set ... --send-cookie on`（或 `peer add --send-cookie on` / 启用已授权推送的 `peer on`）时，若状态缺失或为 `needs_authorization`，CLI 会在写配置前自动触发一次 `abx agentcookie setup` 授权向导，成功后写回 `ok` 并继续开启；非交互终端则拒绝修改配置并提示先运行 `abx agentcookie setup`。之后下一轮自动恢复导出与推送（ADR 0020）。**cookie sink 不按来源节点做白名单**：是否泄漏 cookie 由源节点的 `send_cookie` 决定，接收端对来自已批准节点的推送一律接收并按 source_id 保存。sink 按 source_id（source 节点的稳定 uid）原子写入 `<home>/.agentcookie/sources/<source_uid>/cookies-plain.db`（0600）；首个成功推送的 source 原子记录为 `<home>/.agentcookie/sources/default` 且之后不变（旧版按显示名记录的默认 source 在该 source 升级后首次推送时自动迁移为 uid），其他 source 的快照同样保留。sink 的 9998 端口会自动加入允许转发列表，不需要手工 `--sink-url`、relay 或开放公网端口。切换 `hub↔node`、`source↔sink` 或 `cookie_sync=off` 时会清理不再需要的 abx 托管旧服务（包括历史 agentcookie-source/agentcookie-sink/旧 watch），不动非托管文件。不同 node 的稳定 uid 不同，不再因显示名相同而共用 source 目录；旧版按显示名遗留的 sidecar 目录仍保留，默认指针会随首次新 uid 推送迁移。
- **hub 是一等 node（统一客户端身份，ADR 0019 / 0021）**：hub 与普通 node 共享 `uid + node_key` 身份、显示名与授权/grant 语义；hub 的 `cookie_sync` 同样支持 `source`（常驻进程会在后台启动 source worker，经 self-uplink 向 `enabled && send_cookie` 的对端推送本机 Chrome 快照）。hub 角色忽略手工配置的 `[[node.hubs]]` 条目（客户端只使用自身 self-uplink，`abx doctor` 会告警）。hub 不维护 `[[node.hubs]]`：`abx hub` 启动或客户端命令首次运行会把旧 hub 配置原地迁移为 `role = "hub"` 并原子补齐 `node_key`（0600，文件锁，保留 `id`/`listen`/`network_token`/`peers` 与审批注册表，不轮换 token，不写 `hub-nodes.json`）；无 `role`、无 `hubs` 但已有 `node_key` 的混合形态不会自动改写，客户端报错会提示运行一次 `abx hub` 或添加 `role = "hub"`。客户端命令通过统一 `NodeClient` 解析：普通 node 取 `[[node.hubs]]`；hub 生成一条 self-uplink，地址由 `[node].listen` 映射为回环地址（`0.0.0.0`→`127.0.0.1`、`::`→`::1`，具体非回环监听地址会明确报错并要求改为通配/回环监听），线协议 `source_node` 使用稳定 uid（hub 自身为 hub uid），密钥与普通 node 一样按稳定身份/兼容盐从 `node_key` 派生；`"hub"` 仍保留为管理/peer 目标选择器别名。因此 hub 本机直接运行 `abw nodes`、`abw --cdp node://<id>`、`abx connect --node <id>` 即可访问其他节点，无需第二套配置或服务，也无需重新审批已有节点。
- hub、node 的常驻命令分别是 `abx hub`、`abx node`；node 可同时连接多个 hub。`abx connect --node` / `abw --cdp node://` 在只配置一个路由时可省略 hub，多 hub 时用 `<hub>/<node_id>`（`<hub>` 支持 uid、当前显示名或地址；同名多 hub 时需用 uid/地址，或 `abx connect --hub <uid|名称|地址> --node <id>`）选择路由；目标 `node_id` 先经 hub `Lookup` 解析为稳定 uid 再绑定，避免目标改名后连接失效；hub 本机的唯一路由是自身 self-uplink（名称为 `[node].id`，也可用 `abx node hub list` 查看/`--hub` 指定）。
- 默认值：`--id` 缺省取配置 `[node].id`，再缺省取净化后的主机名；**hub 默认监听 `0.0.0.0:7940`**，**node 默认监听 `127.0.0.1:7940`**（只回环；跨机直连需显式 `--listen 0.0.0.0:7940` 或 `[node].listen`，即使只监听回环仍可通过 hub 中继访问 node）。`--advertise` 可省略，节点注册时缺省由 hub 使用来源 IP + 监听端口推断；监听非回环地址时启动日志会给出明文协议提醒。
- 直连：连接方先向 hub 查询目标节点公告地址，尝试直接连接目标节点的监听端口（900ms 超时），失败则改为 hub 中继；hub 自身作为目标时同样适用（cookie 目标的 `node_id = "hub"` 即指向 hub 自身）。hub 会校验节点注册时自报的 `advertise` 必须是合法 `host:port`。
- **目标端口白名单**：默认只允许转发 `remote.port`（默认 9222），以及 cookie sink 节点自动允许的 9998；其他端口需在 `[node].allowed_ports` 显式列出（如 `allowed_ports = [9223]`），目标节点与 hub 都会校验，端口 0 永远拒绝。
- **心跳、快速失败与小步加固**：控制连接每 10s 互发 Ping/Pong，35s 无消息即判定离线（节点按 2s→30s 指数退避 + 抖动重连）；所有节点网络 TCP 连接启用 keepalive（30s 空闲 / 10s 间隔 / 3 次重试）；控制消息外层带协议 `version`（当前 3）与可选 `req_id`，响应原样回显；`stream_id` 用 CSPRNG 生成，`pending_relays` 过期清理并主动关闭晚到的 `RelayJoin`；目标端口不在白名单或本机不可达会立即回传错误，不等待 15s 中继超时。配置文件、state 与 session 注册表的读改写使用 `.lock` 进程间互斥。
- **Chrome 访问控制（allowlist + 一次性 grant）**：`[node].chrome_access` 默认 `"all"`，表示所有已批准节点都可访问本机允许转发的端口；切到 `"allowlist"` 后，仅 `[[node.peers]]` 中 `enabled && allow_chrome` 且 `hub`/`node_id` 匹配的来源可访问本机 Chrome（cookie sink 9998 不受 allowlist 限制，仍由发送端 `send_cookie` 决定）。连接方走 allowlist 目标时，先向 hub 发送 `Authorize`（携带自身 `source_node` 与 `node_key`），hub 校验来源身份并代查目标策略/请求目标签发一次性 grant（30s TTL，绑定 hub、来源与端口），目标节点实时读取当前配置复核后放行；`Connect`/`RelayOpen`/`RelayRequest` 都需携带有效 grant，使用一次即失效。直连与 hub 中继路径执行同一策略；`ListChrome` 需要合法身份，返回 hub 自身与已批准节点（排除查询者自身）的在线/允许/Chrome 监听探测结果。
- **外部目标参数互斥**：`--cdp`（含 `node://`）/ `--auto-connect` 最多选一种，且不能与 `--state node:<source-uid>` / `--profile node:<source-uid>` / `--no-cookie-sync` / `--strict-cookie-sync` 或显式 `--state` 同时使用（退出码 2）。
- 安全：节点控制协议与转发连接都校验审批后下发的共享 token（不可为空、常量时间比较）；agent-browser / agentcookie 子进程 stderr 进入错误信息前会截断到 200 字符并去除控制字符（session id 推导子进程有 10s 超时）；sidecar 写入带 `.lock` 跨进程锁；`node_key` 与 `network_token` 只保存在 0600 配置文件，不打印到日志/状态/报错；审批注册表只存密钥摘要并加锁原子写；控制/数据协议为**明文 TCP，无 TLS**。**信任模型（ADR 0017 + ADR 0018）**：通过 hub 审批并成功连上的节点视为可信；入站 cookie sink 不设来源白名单（由发送端 `send_cookie` 决定是否推送；sink 收到的 `source_id`（稳定 uid）由发送节点自报，已批准节点间可互相覆盖同 uid 的 sidecar，日志会记录接收到的 source 标识），出站 Chrome 访问由目标节点 `chrome_access = "allowlist"` + `[[node.peers]].allow_chrome` 决定；`Register`/`Authorize`/`ListChrome` 由 hub 校验 `node_key` 派生身份，allowlist 连接由目标节点签发一次性 grant。仅应在可信局域网或 WireGuard / Tailscale / SSH 隧道内使用，不要把 7940 暴露到公网。并发连接上限 256，同一 IP 60s 内鉴权失败 10 次封禁 30s。不再提供 `--token` 命令行参数或手工 token 环境变量，避免 token 出现在 argv。
- 权限说明：state/注册表/sidecar 等文件的 `0600` / 目录 `0700` 加固仅在 Unix（Linux/macOS）生效，Windows 依赖用户目录默认 ACL。
- 卸载：`abx uninstall` 只删除带 `# managed by abx` 标记的配置/服务，保留用户自行修改的其他配置；macOS 安装服务前会自动创建 `~/.abx` 日志目录。

## 安装

### npm（推荐）

npm 包名 `abx-cli`（`abx` / `abw` 两个 bin，按平台安装 `abx-cli-<os>-<arch>` 预编译二进制）：

```bash
npm install -g abx-cli
abx --version
abw --version
```

支持平台：`linux-x64`、`linux-arm64`、`darwin-arm64`、`darwin-x64`。安装 `abw` 需要的 `agent-browser`：

```bash
npm install -g agent-browser
```

### crates.io / Cargo

从 0.2.0 起同时发布到 crates.io，`cargo install abx` 会安装 `abx` 与 `abw` 两个二进制：

```bash
cargo install abx --version 0.2.0-alpha.25 --locked
abx --version
abw --version
```

预发布版本通过 npm dist-tag 安装，例如 alpha：

```bash
npm install -g abx-cli@alpha
```

需要 Rust 1.89+（edition 2024）与 C 编译器（构建 bundled rusqlite），首次安装会在本地编译。

### 从源码构建

需要 Rust stable（edition 2024）与 C 编译器（构建 bundled rusqlite）：

```bash
cargo build --release --workspace
# 产物：target/release/abx 与 target/release/abw
```

### 依赖与自动下载

- `agent-browser`：外部依赖，`abw` 从 `PATH` 解析（也可用 `ABX_AGENT_BROWSER` 或配置 `agent_browser_path`）。
- `agentcookie`：仅 cookie source（通常 macOS node）需要，由 `abx init` 自动下载官方 `.tar.gz`、解压并托管到 `~/.local/share/abx/bin/agentcookie-v1.11.0`（sha256 校验；macOS 额外 `codesign --verify --deep --strict`），用于本机 `agentcookie export` 读取 Chrome cookie；sink 节点不下载也不运行 agentcookie。GitHub 不可达时可设置 `ABX_AGENTCOOKIE_MIRROR`（镜像目录，直接拼文件名）或 `ABX_AGENTCOOKIE_ASSET`；已有二进制可直接用 `ABX_AGENTCOOKIE=/path/to/agentcookie`。

## 快速开始（各机器初始化一次即可）

1. 在固定地址机器（通常是 Linux 服务器）初始化 hub：

```bash
npm install -g abx-cli
abx init --as hub            # 自动取主机名、生成内部 token、监听 0.0.0.0:7940，并默认启用 cookie sink
```

2. 需要作为 cookie sink 的 Linux 节点（如 n37）初始化 node 并连接 hub：

```bash
abx init --as node
abx node hub add 10.66.0.5:7940
# 默认 cookie_sync=sink：由 abx node 内置监听 127.0.0.1:9998 接收推送，并安装 abx-node / abx-watch systemd user 单元；不安装 agentcookie
```

3. Mac 初始化 node（默认自动成为 cookie source）并连接 hub：

```bash
abx init --as node
abx node hub add 10.66.0.5          # 省略端口默认 7940；自动发现 hub 显示名/uid
# 到此只申请入网。仅在确认要向 win11 共享本机 Chrome 登录态时才执行下一行：
# abx node peer set win11 --send-cookie on   # macOS 首次开启时会在交互终端自动触发一次钥匙串授权
# 仅安装 LaunchAgent com.yinhangfeng.abx-node：abx node 内置 source worker 在 Chrome cookie 变化时
# 调用本机 agentcookie export，并将加密快照经节点网络推给目标节点的 9998 端口
# 同步给其他节点：abx node peer add n37 win11/n37 --send-cookie on；关闭某个对端：abx node peer set <名称> --send-cookie off
```

4. 在 hub 上批准新节点，随后节点自动拿到网络 token 并上线：

```bash
abx hub pending
abx hub approve mac-1
abx hub approve n37
```

不再生成 `sink.yaml` / `source.yaml`，也没有 `shared_secret` 或独立的 agentcookie source/sink 服务。source 的 `abx node` 每次推送前都会重新读取 `config.toml` 中 peer 的 `send_cookie` 与所属 hub 的最新 `network_token`；hub 批准或轮换 token 后无需重启额外服务。sink 端每次请求实时读取配置中的 token，不按来源节点做白名单（推送与否由源节点 `send_cookie` 决定）；sink 将首个成功推送的 source 记为默认 source，其他 source 需显式指定。旧 `[[node.cookie_targets]]` 会在读取配置时自动迁移为 `[[node.peers]]`。

5. 远端使用（在 Linux sink 节点上）：

```bash
abx sync                                        # 默认 source 的 sidecar → ~/.cache/abx/state.json（幂等）
abx sync --source mac-2                         # 指定 source → ~/.cache/abx/states/mac-2.json
abx watch                                       # 常驻监听默认 source 的 sidecar 变化并增量注入
abx watch --source mac-2                        # 监听并注入归属 mac-2 的 session
abw --state node:<source-uid> --session-scope worktree open https://example.com   # 一次性使用该远端 source 快照并自动隔离 session
abw --profile node:<source-uid> --session-scope worktree open https://example.com # 使用自动创建/更新的托管远端 profile 并自动隔离 session
abw --profile Default --session local1 open https://example.com  # 同机使用 agent-browser 原生 Chrome profile
abw --session-scope worktree open https://example.com           # 不注入远端 Cookie（普通命令不写注册表）
SESSION="$(abw session id --scope worktree --prefix abw-worktree)"  # 需要手动 inject 时对应自动生成的 session id
abx inject --session "$SESSION" --no-sync       # 手动向单个 session 注入一次（默认 source）
abx inject --all-managed --source mac-2 --dry-run  # 只列出将注入的 managed session
```

`--session-scope` 也可用环境变量 `ABX_SESSION_SCOPE` 设置（`--session-scope off` 可覆盖关闭）；推导失败或返回非法 id 时会告警并回退默认 session（未隔离）。`--cdp` / `--no-cookie-sync` 下同样套用 session 隔离，但不刷新/注入 Cookie（分别注册为 external / disabled）；显式 `--state` 也套用 session 隔离，但由调用方自行维护 state。

6. 远程使用任意节点上的 Chrome：

在目标机器 Chrome 打开 `chrome://inspect/#remote-debugging` 并开启「Allow remote debugging」，然后在任意节点执行：

```bash
abw nodes                                        # 查看可连接的节点 Chrome（--all 含离线/被拒绝，--json 输出详情）
abw nodes --hub win11 --json
abw --cdp node://mac-1 open https://example.com        # 经节点网络转发；Chrome 144+ 自动使用 DevToolsActivePort 的 ws 端点
abw --cdp node://mac-1 --session s1 snapshot -i        # 同 session 复用常驻本地转发器、固定端口与 CDP 端点
abw --session s1 close                           # 关闭 session 并停止其常驻转发器（close --all 清理全部）
abw --cdp node://mac-1:9333 --session s1 open https://example.com
abw --cdp 9222 open https://example.com            # 只连本机 9222（原生 --cdp 透传）
abw --cdp 9222 --pin-tab open https://example.com  # 需要固定 tab 时自行追加
```

Chrome 144+ 的新版调试开关不再暴露 `/json/version`，只在 Chrome 用户数据目录写入 `DevToolsActivePort`（端口 + `/devtools/browser/<uuid>`）。`abw --cdp node://...` 会自动读取该文件（由目标节点本机读取并经 `ListChrome` 返回路径），把 `--cdp` 自动切换为 `ws://127.0.0.1:<端口>/devtools/browser/<uuid>`，旧版 Chrome 仍走原端口发现；自定义 Chrome 用户数据目录可用 `ABX_CHROME_USER_DATA_DIR` 指定。连接时目标 Chrome 可能弹出远程调试授权确认框，需要在目标机器上点击「允许」。同一 `--session` 经 `abw --cdp node://...` 访问同一目标时首次命令启动常驻本地转发器（仅监听 `127.0.0.1`），后续 `open`/`snapshot`/`get url`/`tab list` 等命令复用同一端口和 `--cdp` 端点，因此只在首次建立浏览器级 CDP 连接时确认一次；Chrome 144+ 的确认按新的浏览器级 CDP 连接触发，新 session、`close` 后重开、转发器或 agent-browser daemon 重建时会再次询问，abx 不会自动点击或绕过。`abw --session <id> close` 无论 agent-browser 退出码如何都会尽力停止对应转发器（close 本身不注入 cookie state），`abw close --all` 停止全部；同一 session 改成 `--cdp`/本机目标时也会回收旧转发器。`chrome_ws_path` / `node_uid` 迟到解析或路径变化只原地更新元数据，不重建转发器、不换端口；目标节点变化或 abw 版本变化才重建。无活跃连接空闲 1 小时后自动退出（`ABX_FORWARD_IDLE_SECS` 可调整秒数，`0` 禁用）；转发器若发现元数据被删除/替换或收到绑定自身 PID 的停止标记会在 200ms 内自清理退出。转发器元数据位于 `~/.cache/abx/forwarders/`（目录 0700、文件 0600，不保存 token/`node_key`，子进程 stderr 写入 `<hash>.log`），每条新连接都会重新读取配置并走现有节点鉴权/allowlist/grant；Linux 上还通过 `/proc/net/tcp` 校验 loopback 对端 UID 与当前进程一致（macOS 依赖本机单用户隔离）。

连接方身份校验使用本机稳定 `uid`（`source_node`）与从 `[node].node_key` 按 hub 稳定 uid 派生的密钥（旧配置沿用原本地名盐，已批准密钥不变）；hub 本机作为连接方时以 `source_node = <hub uid>` + self-uplink 派生密钥访问（服务端校验来源确实为本 hub uid 且来自 hub 回环地址，仍校验非空派生密钥摘要）。若目标节点启用了 `chrome_access = "allowlist"`，还需在目标节点上把该来源加入 `[[node.peers]]` 并设置 `allow_chrome = true`（普通 node 示例：`abx node peer add mac-1 win11/mac-1 --allow-chrome on --send-cookie off`，`peer add` 会把 `mac-1` 解析为稳定 uid 绑定；允许 hub 本机访问示例：使用自动创建的 hub 自身 peer `node_id = "hub"`、`node_uid = <hub uid>` 且 `allow_chrome = true`，`hub` 字段为 hub uid，可用 `abx node peer set <peer> --allow-chrome on`，再执行 `abx node chrome-access allowlist`）。目标节点按 hub uid + 目标稳定 `node_uid` 匹配来源（旧 `node_id` 兼容）；hub 自身以 hub uid 出现在线协议中。

7. 诊断、状态与卸载：

```bash
abx doctor [--json]      # config / agent-browser / agentcookie（仅 source）/ cookie-source / sidecar / state / registry / service / node / skill
abx status [--json]      # state/sidecar 时间与数量、managed session 数、最后注入时间、cookieSourceState、node、skill
abx skill show [--json]  # 只读输出 abx 自身 skill（不落盘、不安装）
abw skill install [--force] [--dry-run]     # 安装/覆盖 abw 改版 agent-browser skill（先备份旧文件）
abw skill uninstall [--dry-run]             # 恢复旧备份或删除改版 skill
abx uninstall [--dry-run]   # 仅删除带 # managed by abx 标记的文件/服务单元；技能有备份则恢复
```

## 角色说明

`abx init --as` 只有两个角色：`hub` 与 `node`（缺省 `node`）。cookie 同步角色按平台自动决定，可用 `--cookie-sync source|sink|off` 覆盖：

| 角色 | 平台 | 作用 |
| --- | --- | --- |
| `hub` | 任意（通常 Linux） | 节点网络 hub，同时是完整 node：自动生成/保留内部网络 token 与自身 `node_key`，写入 `role = "hub"`，安装 `abx hub` 常驻服务，默认启用 `cookie_sync = "sink"`（由 `abx hub` 内置提供 9998 sink 并安装 `abx-watch`），安装 `abw`/skill；本机无需额外配置即可 `abw nodes` / `abw --cdp node://` / `abx connect --node` |
| `node` | 任意 | 节点网络普通节点：生成 `role = "node"` 与 `node_key`，安装 `abx node` 常驻服务（本地初始化与连接 hub 分离）；Linux 默认 `sink`，macOS 默认 `source`，安装 `abw`/skill |

## 命令速查

```
abx init [--as <hub|node>] [--id <node-id>] [--listen <host:port>] [--advertise <host:port>]
         [--cookie-sync <source|sink|off>] [--dry-run]
abx hub [--id <id>] [--listen <host:port>] [--advertise <host:port>]
abx hub pending | approve <node-id> | revoke <node-id> | nodes
abx node [--id <id>] [--listen <host:port>] [--advertise <host:port>]
abx node hub add <host[:port]> | list [--json] | remove <uid|name|address>   # 端口缺省 7940
abx node rename <new-id>                  # 改显示名；稳定 uid/密钥/审批不变
abx hub rename <new-id>                   # 改 hub 显示名；稳定 uid/密钥/审批/连接不变
abx node peer list [--json] | add <name> <hub>/<node_id> [--send-cookie on|off] [--allow-chrome on|off]
abx node peer remove <name> | on <name> | off <name> | set <name> [--send-cookie on|off] [--allow-chrome on|off]
abx node chrome-access [all|allowlist]
abx connect --node <id> [--remote <port>] [--local <host:port>] [--hub <name|host:port>] [--once]
         # --local 缺省 127.0.0.1:0（系统分配并打印实际地址）
abx uninstall [--dry-run]
abx sync [--source <source-id>] [--force] [--json]
abx cookie pull --node <uid|显示名> [--hub <HUB>] [--no-sync] [--json]
abx watch [--source <source-id>] [--interval <ms>] [--dry-run] [--json]
abx inject --session <name> | --cdp <url> | --all-managed [--source <source-id>] [--no-sync] [--dry-run] [--json]
abx agentcookie <args...>
abx agentcookie setup     # macOS 一次性钥匙串授权并验证导出（首次开启 --send-cookie on 会自动触发；也可手工重试）
abx skill show [--json]      # 只读输出 abx 自身 skill（不落盘、不安装）
abx doctor [--json]
abx status [--json]

abw [--state node:<source-uid> | --profile node:<source-uid>] [--no-cookie-sync] [--strict-cookie-sync] [--session-scope <worktree|cwd|git-root|off>] [--cdp <port|url|node://[<hub>/]<id>[:port]>] [--auto-connect] [--pin-tab|--no-pin-tab] <agent-browser 参数...>
abw nodes [--hub <HUB>] [--all] [--json]
abw cookie-sources [--json]
abw skill install [--force] [--dry-run]     # 改版官方 agent-browser skill 并覆盖到 ~/.agents/skills/agent-browser/SKILL.md
abw skill uninstall [--dry-run]
```

所有支持 `--json` 的命令统一输出 envelope：成功 `{ "ok": true, "data": ... }`；失败时 `abx` 用 `{ "ok": false, "error": "..." }`，`abw nodes` / `abw cookie-sources` 用 `{ "ok": false, "data": ..., "errors": [...] }`（支持多 hub 部分失败）。参数/配置错误也遵守该格式。

## 配置与环境变量

配置文件 `~/.config/abx/config.toml`（`abx init` 首次生成带注释默认值；`ABX_CONFIG` 可覆盖路径）：

```toml
[watch]
interval_ms = 5000
[remote]
# 远程 Chrome 调试默认端口（abx connect --remote / 节点 chrome_port 未指定端口时使用）
port = 9222
[cookie]
max = 3000
[node]
# id = "mac-1"
listen = "127.0.0.1:7940"   # 跨机直连需改为 0.0.0.0:7940
# advertise = "192.168.1.10:7940"
# 节点身份密钥（abx init --as node 自动生成；用于向各 hub 申请加入）
# 本机角色：hub（同时可作为客户端访问其他节点）或 node；旧配置缺省时自动迁移
# role = "hub"
# uid = "u..."        # 由 node_key 确定性派生的稳定身份（可省略，加载时自动派生）
# node_key = "..."   # hub 与 node 均自动生成，不打印
# hub 角色自身使用的网络 token（由 abx init --as hub 生成）
network_token = ""
# cookie 同步角色：source / sink / off（init 按平台自动配置）
# cookie_sync = "source"
# 本机 Chrome / 远程端口的入站访问策略：all（所有已批准节点）或 allowlist（仅 peers 中 enabled && allow_chrome）
chrome_access = "all"
# 除 remote.port 与 cookie sink 9998 外额外允许转发的本地端口
# allowed_ports = [9223]
# 可选：agent_browser_path / state_path / sidecar_db / domain_allowlist / domain_blocklist

# 连接的 hub（可多个；用 `abx node hub add <host[:port]>` 维护，自动发现名称/uid；network_token 审批后自动写回）
# [[node.hubs]]
# uid = "u..."         # hub 稳定 uid（路由与密钥派生绑定）
# name = "win11"       # hub 当前显示名快照（可随 hub 改名刷新）
# key_salt = ""        # 旧配置迁移保留旧本地名盐，保证已批准密钥不变
# address = "10.66.0.5:7940"
# network_token = ""

# 统一对端授权表（用 `abx node peer` 维护）
# send_cookie 控制本机是否向对端推送 cookie（出站）；allow_chrome 控制是否允许对端连接本机 Chrome（入站，需 chrome_access="allowlist"）
# [[node.peers]]
# name = "win11"       # 本机内唯一别名
# hub = "u..."         # 经由哪个已配置 hub 路由（hub uid；旧配置自动迁移）
# node_id = "hub"      # 目标节点当前显示名；"hub" 表示 hub 自身
# node_uid = "u..."    # 目标节点稳定 uid（peer add 时经 hub Lookup 解析并绑定）
# enabled = true       # 停用后 send_cookie 与 allow_chrome 同时失效
# send_cookie = false  # 仅向经确认的目标显式开启
# allow_chrome = false # 默认 false
```

常用环境变量：`ABX_CONFIG`、`ABX_STATE_PATH`、`ABX_SIDECAR_DB`、`ABX_AGENT_BROWSER`、`ABX_AGENTCOOKIE`、`ABX_AGENTCOOKIE_MIRROR`、`ABX_AGENTCOOKIE_ASSET`、`ABX_REMOTE_PORT`、`ABX_CHROME_USER_DATA_DIR`（自定义 Chrome 用户数据目录，用于读取 `DevToolsActivePort`）、`ABX_WATCH_INTERVAL_MS`、`ABX_COOKIE_MAX_AGE_SECS`（`abw` 自动补拉的快照 TTL，默认 120 秒，0 表示每次启动都补拉；负数/非数字回落默认）、`ABX_COOKIE_DEBOUNCE_MS`（source watcher 的 debounce，默认 500ms）、`ABX_COOKIE_MIN_PUSH_SECS`（source 最小推送间隔，默认 30 秒）、`ABX_COOKIE_BASELINE_SECS`（source baseline，默认 30 秒）、`ABX_COOKIE_FALLBACK_SECS`（watcher 不可用时的 fallback 轮询，默认 3 秒）、`ABX_SESSION_SCOPE`、`ABX_FORWARD_IDLE_SECS`（`abw --cdp node://` session 转发器空闲回收秒数，默认 3600，0 禁用）、`ABX_NODE_ID`、`ABX_NODE_LISTEN`、`ABX_NODE_ADVERTISE`、`AGENT_BROWSER_SESSION`、`AGENT_BROWSER_STATE`；优先级 CLI > 环境变量 > 配置/角色 > 默认值。`ABX_COOKIE_SOURCE` 已移除（正常命令设置它会退出码 2 并提示改用 `abw --state node:<source-uid>` 或 `abw --profile node:<source-uid>`）；`ABX_NO_COOKIE_SYNC` 也已移除（设置后仅打印一次提示，不再影响行为）；`ABX_DATA_DIR` 可覆盖托管 profile 所在的 data 目录。节点网络 token / `node_key` 不再提供手工环境变量覆盖。

## 排错

- 升级后先执行 `abx doctor` 核对 PATH 实际选中的 `abw` 及版本。若命中旧副本，优先调整 PATH；不要直接覆盖来源不明的程序。
- 节点已批准却报协议版本不兼容或响应缺少 `req_id`：比较两台机器上已安装的 CLI 版本与 hub/node **启动日志**中的版本。升级不会替换内存中的进程；确认维护窗口后重启仍运行旧版本的服务（例如 Linux hub：`systemctl --user restart abx-hub.service`），再查 `abx node hub list`，不用重复审批。

- `abx doctor` 显示 `service` warn：容器/WSL 可能没有 systemd user bus，可手动执行提示里的 `systemctl --user daemon-reload` 与 `systemctl --user enable --now <unit>`；systemd 单元内 `PATH` 使用通用默认值，若 `agent-browser` 装在 nvm 等自定义目录，请修改单元里的 `Environment=PATH=...`（或设置 `ABX_AGENT_BROWSER`）。
- `abx agentcookie` 退出 127：未找到托管二进制；source 节点运行 `abx init` 下载，或设置 `ABX_AGENTCOOKIE`。sink 节点不需要 agentcookie（`abw` 只消费已推送的快照；同机登录态用 agent-browser 原生 `--profile` / `abw --cdp`）。
- 下载 agentcookie 失败（GitHub https 被拦）：设置 `ABX_AGENTCOOKIE_MIRROR` / `ABX_AGENTCOOKIE_ASSET`，或手动把二进制放到 `~/.local/share/abx/bin/agentcookie-v1.11.0`。
- macOS 反复弹出「security 想要使用…Chrome Safe Storage…密钥串」：`agentcookie export` 读取 Keychain 超时/未授权时，后台 source worker 会把 `~/.cache/abx/cookie-source-state.json` 写为 `needs_authorization` 并暂停导出，不再按事件/30 秒 baseline 反复重试触发弹窗。请先关闭残留弹窗；在 macOS 交互终端重新执行 `abx node peer set <peer> --send-cookie on` 会自动触发一次授权向导，也可直接运行 `abx agentcookie setup`，按提示输入一次登录密码完成授权并验证导出；成功后状态写回 `ok`，后台自动恢复同步，无需重启服务或改 `send_cookie`。不要使用 `--any-app` 放宽权限；如果弹窗仍卡住，检查是否有残留的 `security` 进程并重试。
- 登录态没同步：确认 source 节点 `abx node` 为运行态（`launchctl print gui/$(id -u)/com.yinhangfeng.abx-node` 或 `systemctl --user status abx-node`），用 `abx node peer list` 确认对端 `enabled=on` 且 `send_cookie=on`、所属 hub 的 token 已配置（`abx node hub list`），并确认 target 节点 `cookie_sync = "sink"` 且 `abx-node`（hub 上的 `abx-hub`）/`abx-watch` active；`abx status` 可查看 `cookieSourceState`、`cookieSources`、默认 source 与各 source 的 sidecar/state，`abw cookie-sources` 可查看 sink 上可用 source 与默认 source。`abx sync --force` 与 `abx inject --all-managed --dry-run` 可手动验证链路；sink 快照过期或 source 在线但 Cookie 未变化时，用 `abx cookie pull --node <uid|显示名>` 主动让 source 补推一次（`abw` 也会按 `ABX_COOKIE_MAX_AGE_SECS` 自动补拉）。启动 session 时需显式指定 `abw --state node:<source-uid>` 或 `abw --profile node:<source-uid>`（省略不会注入 Cookie）；默认 watcher / `inject --all-managed` 已覆盖全部 source，也可用 `abx sync --source <source-uid> --force` 重建指定 source 的 state，或用 `abx watch --source <source-uid>` 仅监听单个 source。
- source 推送失败：看 source 的 `abx-node` 日志（导出失败、目标离线、token 未就绪/被拒绝、目标端口未放行）；确认目标节点已通过该 hub 审批、`cookie_sync = "sink"`、sink 9998 自动在白名单中。sink 上 `~/.agentcookie/sources/<source_uid>/cookies-plain.db` 应更新；`~/.agentcookie/sources/default` 记录首个成功推送的 source（旧版按显示名记录的默认指针会在该 source 升级后首次认证推送时自动迁移为 uid），删除它不会自动重选（如需更换默认 source 可停止服务后手动调整该文件并重跑 `abx sync`）。不同 node 的 uid 不同，显示名重复不会共用 source 目录。
- 哪些站点无法同步：只同步 cookie，不含 localStorage / IndexedDB；DBSC 绑定会话的站点（如 Google）复制 cookie 无效；`abx skill show` 只读输出内置的 abx 自身 skill（`crates/abx/skills/abx/SKILL.md`，接通机器、使用链路、诊断与边界），不落盘、不安装。`abw skill install` 才会读取官方 agent-browser skill、替换为 `abw` 并追加 abx 扩展，覆盖写入 `~/.agents/skills/agent-browser/SKILL.md`（旧文件备份为 `SKILL.md.bak.<ts>`）；`abx init` 自动执行同一安装。
- 跳过注入的 session：`abx inject --all-managed --dry-run` / `abx watch --dry-run` 的 `skipped` 会显示 `disabled`（`--no-cookie-sync`）、`external`（`--cdp`，含 `node://` / `--auto-connect`）、`unregistered`、`source-unavailable`（该 source 本次加载失败，详见 `errors`）、`other-source`（session 注册的 `cookieSource` 与本次 source 不一致）。
- 同机 Chrome 登录态没进新浏览器：确认使用 agent-browser 原生 `--profile <name|path>`（如 `abw --profile Default --session <name> open <url>`；不要误写成 `--profile node:<source-uid>`，后者是托管远端 profile），可用 `agent-browser profiles` 查看 profile 名；`--cdp`/`--auto-connect` 连接已有 Chrome，不会注入 Cookie，不能用来验证新浏览器登录态。跨节点登录态缺失则检查 source 的 `abx-node` 与 `send_cookie=on`、sink 的 `abx sync` / `abx-watch`，并用 `abx status` / `abw cookie-sources` 查看，再显式用 `abw --state node:<source-uid>` 或 `abw --profile node:<source-uid>` 启动；托管 profile 位于 `~/.local/share/abx/profiles/node/<source-uid>`（受 `ABX_DATA_DIR` 影响）。
- 旧 hub 升级后提示 hub 身份校验失败/缺少 node_key：新版 hub 与发起端 CLI 需同时升级并重启一次 `abx hub`（启动时自动生成 `node_key` 并写 `role = "hub"`，保留 token、peers 与现有节点审批，无需重新审批）；hub 配置自身 `[node].listen` 为具体非回环 IP 时会报错，请改为 `0.0.0.0`、`::` 或回环地址，不要放宽 hub 自身来源的 loopback/uid 校验限制。可用 `abx status --json` 的 `node.role` 与 `abx doctor` 确认迁移状态。
- `abw --cdp node://...` 连不上：先用 `abw nodes --all` 查看节点在线/允许/Chrome 监听/原因，确认节点是否还在等待审批（hub 上 `abx hub pending`，批准 `abx hub approve <id>`；节点日志应提示等待批准）、`abx status` 看对应 hub 的 token 是否已配置、目标节点已运行 `abx node` 且与本机网络可达；临时用 `abx connect --node <id> --hub <hub> --once` 验证隧道，再检查目标 Chrome 是否打开 `chrome://inspect/#remote-debugging` 并开启「Allow remote debugging」。Chrome 144+ 下若目标 Chrome 弹出远程调试授权框需点击「允许」；同一 `--session` 的后续 `abw --cdp node://` 命令应复用同一本地端口与 CDP 端点，若每次仍重复弹窗，先确认两端已升级、没有过早的 `ABX_FORWARD_IDLE_SECS` 回收且 agent-browser daemon 未重启，必要时 `abw --session <id> close` 后重建连接；`abw nodes --json` 的 `chromeWsPath` 可确认是否已识别 `DevToolsActivePort`（缺失时检查目标 Chrome 的端口是否等于配置的 `remote.port`，自定义用户数据目录设置 `ABX_CHROME_USER_DATA_DIR`）。若配置了多个 hub，确认 `--cdp node://<hub>/<id>` 或 `abx connect --hub` 选对路由。若报「目标端口不在允许转发列表」，在目标节点 `[node].allowed_ports` 中加入该端口；若目标 `chrome_access = "allowlist"`，确认目标 peer 中该来源 `enabled && allow_chrome` 且 `hub`/`node_uid` 匹配（`abx node peer list`，hub 自身为 `node_id = "hub"`）；若提示身份校验失败，确认双方已审批且本机 `[node].id`/`node_key` 完整；若日志提示心跳超时/节点离线，检查 hub 与节点间的网络与 `abx-hub` / `abx-node` 服务状态。

## 本地开发

```bash
just check        # fmt-check → clippy → doc → nextest → doctest → deny → typos → taplo
just test         # cargo nextest run --workspace --all-features
just lint
```

当前测试 356 个（`abx-core` 80、`abx` lib 183、`abx` bin 2、CLI 集成 89、uid 边界 2）。npm 打包演练（无需登录，仅 dry-run）：

```bash
cd npm/abx-cli && npm pack --dry-run
# 用假 dist 目录演练发布脚本：
bash scripts/publish-npm.sh 0.2.0 /path/to/fake-dist --dry-run
# 演练 crates.io 打包（abx-core + abx）：
bash scripts/publish-cargo.sh --dry-run
```

发布流程（`.github/workflows/release.yml`）：打 `vX.Y.Z` tag → 四平台构建 → 上传 GitHub Release 资产 → `scripts/publish-npm.sh` 发布 4 个平台子包与主包 `abx-cli`（npm 认证使用 GitHub Actions OIDC Trusted Publisher，workflow 文件名 `release.yml`，无需 `NPM_TOKEN`；`0.0.1-alpha` 是最初只用于预留包名和引导 Trusted Publisher 的占位版本，平台包尚未包含真实二进制；预发布版本自动使用 `alpha`/`beta`/`rc` 等 dist-tag，不覆盖 `latest`）→ `scripts/publish-cargo.sh` 按依赖顺序发布 `abx-core` 与 `abx` 到 crates.io（配置了 `CARGO_REGISTRY_TOKEN` 时执行）。
