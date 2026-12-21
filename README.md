# abx

Agent Browser eXtension Kit — 把 Mac Chrome 的登录态由 [agentcookie](https://github.com/mvanhorn/agentcookie) 在本机读取导出，再经 abx 节点网络加密推送到远端 sink 节点，供 [agent-browser](https://github.com/vercel-labs/agent-browser) 复用，并提供节点网络、远程 Chrome、多 session、按需注入与 skill 安装。

> 状态：**v0.2 节点网络已实现**：hub/node 审批入网、cookie 同步与远程 Chrome 统一走节点网络，全部 CLI 子命令与 `abw --node` 已实现，校验链（fmt / clippy / rustdoc / test）通过。后续方向见 [docs/DEV_PLAN.md](docs/DEV_PLAN.md)。
>
> 产品需求见 [docs/PRD.md](docs/PRD.md)，实现契约与架构见 [docs/DESIGN.md](docs/DESIGN.md)，开发计划见 [docs/DEV_PLAN.md](docs/DEV_PLAN.md)，决策记录见 [docs/adr/](docs/adr/)，开发约定见 [AGENTS.md](AGENTS.md)。

## 两个命令

- `abx`：初始化、sync、watch、inject、节点网络（hub/node/connect）、agentcookie 包装、skill 安装、doctor/status
- `abw`：agent-browser wrapper（默认注入同步后的 cookie state，可 `--no-cookie-sync` 关闭；`--remote` 连接指定 Chrome；`--node` 经节点网络连接任意节点的 Chrome）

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
└──────────────────────────────┘  abw --node ...  └──────────────────────────────────────┘
```

- 各机器各执行一次 `abx init`：hub 自动生成内部网络 token，node 本地生成 `node_key` 并安装服务；之后用 `abx node hub add` 单独连接一个或多个 hub（初始化与连接解耦），管理员在 hub 上 `abx hub approve <节点id>` 后自动上线，无需手工分发 token。
- cookie 同步与远程 Chrome 都复用节点网络：hub / Linux node 默认是 cookie sink，macOS node 默认是 cookie source。agentcookie 只在 source 本机被调用做 `export`，快照由 `abx node` 加密后经节点隧道推给 sink 的 `abx`（`127.0.0.1:9998`），不再运行 agentcookie source/sink 守护进程，也不使用 `shared_secret` / `sink.yaml` / `source.yaml`。source 节点用 `abx node cookie` 决定向哪些目标节点（`<hub>/<node_id>`）同步，添加 hub 时默认自动开启向该 hub 自身的同步。远程 Chrome 直接用 `abw --node [<hub>/]<节点id>`，不再需要 SSH 反向隧道。
- sink 可为每个 source 保存独立 sidecar（`~/.agentcookie/sources/<source_id>/cookies-plain.db`），首个成功推送的 source 记为默认（`~/.agentcookie/sources/default`）；多个 source 可同时推同一 sink，非默认 source 的 session 用 `abw --cookie-source <source_id>` 或 `ABX_COOKIE_SOURCE=<source_id>` 指定。默认 `abw ...` 会先刷新对应 state（默认 source 为 `~/.cache/abx/state.json`，非默认 source 为 `~/.cache/abx/states/<source_id>.json`），并在启动新浏览器时传入 `--state`；之后由 `abx watch` 在 sidecar 变化时给已注册的 managed session 增量注入（默认 watcher 只处理默认 source，非默认 source 用 `abx watch --source <source_id>`）。
- `abw --no-cookie-sync`、`ABX_NO_COOKIE_SYNC=1`、`--cdp` / `--remote` / `--node` 启动的 session 不会被注入。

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

# 3) 单独连接 hub（可重复执行连接多个 hub）；默认同时开启向该 hub 自身同步 cookie
abx node hub add win11 10.66.0.5:7940
abx node hub list
abx node cookie list   # 查看 cookie 目标（默认已有 win11 -> hub 自身，可关闭或追加其他节点）
# 可选：abx node cookie add n37 win11/n37   # 经 win11 同步给任意 sink 节点

# 4) 在 hub 机器上查看并批准新节点；批准后节点自动获取网络 token 并上线
abx hub pending
abx hub approve mac-1
abx hub nodes          # 查看全部登记节点（pending / approved / revoked）

# 5) 任意节点上：把远端节点的 Chrome 端口转发到本地
abx connect --node mac-1 --local 127.0.0.1:9222
abx connect --node mac-1 --remote 9222 --local 127.0.0.1:9223 --once

# 6) 任意节点上的 abw 直接连任意节点的 Chrome（本地起临时转发，再展开为 --cdp <本地端口> --pin-tab）
abw --node mac-1 open https://example.com
abw --node mac-1:9333 --session s1 open https://example.com
abw --node win11/mac-1 open https://example.com   # 连接多个 hub 时用 <hub>/<node> 选择路由
```

- 配置在 `~/.config/abx/config.toml` 的 `[node]`：`id` / `listen` / `advertise` / `node_key` / `network_token`（hub 角色自身 token）/ `cookie_sync` / `allowed_ports`，以及多个 `[[node.hubs]]`（`name` / `address` / `network_token`）与独立的 `[[node.cookie_targets]]`（`name` / `hub` / `node_id` / `enabled`）；`abx init --as hub|node` 会写入并安装常驻服务（macOS LaunchAgent，Linux systemd user unit：`abx-hub.service` / `abx-node.service`；sink 额外安装 `abx-watch.service` / `com.yinhangfeng.abx-watch`）。
- **免 token 审批入网**：`abx init --as node` 在本地用 CSPRNG 生成 `node_key`（不打印、不回显），node 启动后自动向 hub 发送 `Enroll` 申请；hub 把申请记入 `~/.local/share/abx/hub-nodes.json`（0600，仅保存密钥 SHA-256 摘要）并保持 `pending`。在 hub 执行 `abx hub approve <节点id>` 后，节点下次重试自动拿到网络 token 并原子写回对应 `[[node.hubs]].network_token`，随后正常上线（每个 hub 使用从 `node_key` 独立派生的申请密钥与独立 token）。hub 首次初始化自动生成 32 字节随机网络 token（只保存在 0600 配置，不打印）；未登记/未批准的节点即使拿到共享 token 也不能注册。`abx hub revoke <节点id>` 会吊销节点（拒绝重新入网/注册，在线连接 5 秒内断开）并轮换共享 token，其他已批准节点会自动用 `node_key` 重新获取新 token。
- **cookie 同步统一到节点网络（abx 原生加密传输）**：hub 与 Linux node 默认 `cookie_sync = "sink"`，由 `abx hub` / `abx node` 自身在 `127.0.0.1:9998` 提供 sink 服务并安装 `abx watch`；macOS node 默认 `cookie_sync = "source"`，`abx init` 仅确保本机 agentcookie 二进制与 `~/.config/agentcookie/blocklist.yaml`，不生成任何 agentcookie source/sink 配置或服务。任意两个节点之间都可以同步 cookie，因此同步关系定义在 **source 节点**：`[[node.cookie_targets]]` 每项目标有唯一名称、所属 hub、目标 `node_id`（`hub` 表示 hub 自身）与 `enabled`。`abx node hub add` 默认给新 hub 创建一个指向 hub 自身且启用的目标；用 `abx node cookie list|add|on|off|remove` 或快捷命令 `abx node hub cookie <hub> on|off` 管理。source 的 `abx node` 常驻进程会监听本机 Chrome Cookies DB mtime，变化时调用 `agentcookie export` 导出完整快照，对每个启用目标经节点网络隧道推送到目标节点 9998 端口（先按 hub 节点网络 token 做 SHA-256 密钥流加密与 HMAC-SHA256 认证；sink 依次用自身 `network_token` 和各 `[[node.hubs]].network_token` 校验，因此同一 sink 可接受来自多个不同 token hub 的 source）。sink 按 source_id（source 的 `[node].id`）原子写入 `<home>/.agentcookie/sources/<source_id>/cookies-plain.db`（0600）；首个成功推送的 source 原子记录为 `<home>/.agentcookie/sources/default` 且之后不变，其他 source 的快照同样保留。sink 的 9998 端口会自动加入允许转发列表，不需要手工 `--sink-url`、relay 或开放公网端口。切换 `hub↔node`、`source↔sink` 或 `cookie_sync=off` 时会清理不再需要的 abx 托管旧服务（包括历史 agentcookie-source/agentcookie-sink/旧 watch），不动非托管文件。注意：若不同 hub 下两个 source 使用相同 `[node].id`，sink 侧会共用同一个 source 目录，建议全网节点 id 唯一。
- hub、node 的常驻命令分别是 `abx hub`、`abx node`；node 可同时连接多个 hub。`--node` / `abw --node` 在只配置一个 hub 时可省略 hub，多 hub 时用 `<hub>/<node_id>`（或 `abx connect --hub <名称|地址> --node <id>`）选择经哪个已配置 hub 路由。
- 默认值：`--id` 缺省取配置 `[node].id`，再缺省取净化后的主机名；**hub 默认监听 `0.0.0.0:7940`**，**node 默认监听 `127.0.0.1:7940`**（只回环；跨机直连需显式 `--listen 0.0.0.0:7940` 或 `[node].listen`，即使只监听回环仍可通过 hub 中继访问 node）。`--advertise` 可省略，节点注册时缺省由 hub 使用来源 IP + 监听端口推断；监听非回环地址时启动日志会给出明文协议提醒。
- 直连：连接方先向 hub 查询目标节点公告地址，尝试直接连接目标节点的监听端口（900ms 超时），失败则改为 hub 中继；hub 自身作为目标时同样适用（cookie 目标的 `node_id = "hub"` 即指向 hub 自身）。hub 会校验节点注册时自报的 `advertise` 必须是合法 `host:port`。
- **目标端口白名单**：默认只允许转发 `remote.port`（默认 9222），以及 cookie sink 节点自动允许的 9998；其他端口需在 `[node].allowed_ports` 显式列出（如 `allowed_ports = [9223]`），目标节点与 hub 都会校验，端口 0 永远拒绝。
- **心跳、快速失败与小步加固**：控制连接每 10s 互发 Ping/Pong，35s 无消息即判定离线（节点按 2s→30s 指数退避 + 抖动重连）；所有节点网络 TCP 连接启用 keepalive（30s 空闲 / 10s 间隔 / 3 次重试）；控制消息外层带协议 `version`（当前 1）与可选 `req_id`，响应原样回显；`stream_id` 用 CSPRNG 生成，`pending_relays` 过期清理并主动关闭晚到的 `RelayJoin`；目标端口不在白名单或本机不可达会立即回传错误，不等待 15s 中继超时。配置文件、state 与 session 注册表的读改写使用 `.lock` 进程间互斥。
- **`--node` 参数互斥**：不能与 `--remote` / `--cdp` / `--auto-connect` / `--pin-tab` 同时使用（退出码 2）。
- 安全：节点控制协议与转发连接都校验审批后下发的共享 token（不可为空、常量时间比较）；`node_key` 与 `network_token` 只保存在 0600 配置文件，不打印到日志/状态/报错；审批注册表只存密钥摘要并加锁原子写；控制/数据协议为**明文 TCP，无 TLS**。**信任模型（ADR 0017）**：通过 hub 审批并成功连上的节点全部视为可信，节点之间不做逐节点 ACL 或身份隔离；仅应在可信局域网或 WireGuard / Tailscale / SSH 隧道内使用，不要把 7940 暴露到公网。并发连接上限 256，同一 IP 60s 内鉴权失败 10 次封禁 30s。不再提供 `--token` 命令行参数或手工 token 环境变量，避免 token 出现在 argv。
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
cargo install abx --version 0.2.0 --locked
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
abx node hub add win11 10.66.0.5:7940
# 默认 cookie_sync=sink：由 abx node 内置监听 127.0.0.1:9998 接收推送，并安装 abx-node / abx-watch systemd user 单元；不安装 agentcookie
```

3. Mac 初始化 node（默认自动成为 cookie source）并连接 hub：

```bash
abx init --as node
abx node hub add win11 10.66.0.5:7940
# 默认 cookie_sync=source，且 hub add 默认创建一个指向 hub 自身的 cookie 目标
# 仅安装 LaunchAgent com.yinhangfeng.abx-node：abx node 内置 source worker 在 Chrome cookie 变化时
# 调用本机 agentcookie export，并将加密快照经节点网络推给目标节点的 9998 端口
# 同步给其他节点：abx node cookie add n37 win11/n37；关闭某个目标：abx node cookie off <目标名>
```

4. 在 hub 上批准新节点，随后节点自动拿到网络 token 并上线：

```bash
abx hub pending
abx hub approve mac-1
abx hub approve n37
```

不再生成 `sink.yaml` / `source.yaml`，也没有 `shared_secret` 或独立的 agentcookie source/sink 服务。source 的 `abx node` 每次推送前都会重新读取 `config.toml` 中目标所属 hub 的最新 `network_token`；hub 批准或轮换 token 后无需重启额外服务。sink 端每次请求也实时读取配置中的 token（hub 角色含固定 token 文件兜底），因此多 hub 不同 token 的 source 都能被同一 sink 认证并独立保存。sink 将首个成功推送的 source 记为默认 source；默认 source 的 cookie 直接供 `abw`/`abx sync` 使用，其他 source 需显式指定。

5. 远端使用（在 Linux sink 节点上）：

```bash
abx sync                                        # 默认 source 的 sidecar → ~/.cache/abx/state.json（幂等）
abx sync --source mac-2                         # 指定 source → ~/.cache/abx/states/mac-2.json
abx watch                                       # 常驻监听默认 source 的 sidecar 变化并增量注入
abx watch --source mac-2                        # 监听并注入归属 mac-2 的 session
SESSION="$(abw session id --scope worktree)"    # 每个 worktree 独立 session
abw --session "$SESSION" open https://example.com   # 默认同步并注入默认 source 的 cookie
abw --cookie-source mac-2 --session "$SESSION" open https://example.com  # 使用非默认 source
abx inject --session "$SESSION" --no-sync       # 手动向单个 session 注入一次（默认 source）
abx inject --all-managed --source mac-2 --dry-run  # 只列出将注入的 managed session
```

6. 远程使用任意节点上的 Chrome：

在目标机器 Chrome 打开 `chrome://inspect/#remote-debugging` 并开启「Allow remote debugging」，然后在任意节点执行：

```bash
abw --node mac-1 open https://example.com        # 经节点网络转发到 mac-1:9222，展开为 --cdp <本地端口> --pin-tab
abw --node mac-1:9333 --session s1 open https://example.com
abw --remote open https://example.com            # 只连本机 9222（缺省 [remote].port）
```

7. 诊断、状态与卸载：

```bash
abx doctor [--json]      # config / agent-browser / agentcookie（仅 source）/ sidecar / state / registry / service / node / skill
abx status [--json]      # state/sidecar 时间与数量、managed session 数、最后注入时间、node、skill
abx skill show [--json]  # 只读输出 abx 自身 skill（不落盘、不安装）
abw skill install [--force] [--dry-run]     # 安装/覆盖 abw 改版 agent-browser skill（先备份旧文件）
abw skill uninstall [--dry-run]             # 恢复旧备份或删除改版 skill
abx uninstall [--dry-run]   # 仅删除带 # managed by abx 标记的文件/服务单元；技能有备份则恢复
```

## 角色说明

`abx init --as` 只有两个角色：`hub` 与 `node`（缺省 `node`）。cookie 同步角色按平台自动决定，可用 `--cookie-sync source|sink|off` 覆盖：

| 角色 | 平台 | 作用 |
| --- | --- | --- |
| `hub` | 任意（通常 Linux） | 节点网络 hub：自动生成/保留内部网络 token，安装 `abx hub` 常驻服务，并默认启用 `cookie_sync = "sink"`（由 `abx hub` 内置提供 9998 sink 并安装 `abx-watch`），安装 `abw`/skill |
| `node` | 任意 | 节点网络普通节点：生成 `node_key`，安装 `abx node` 常驻服务（本地初始化与连接 hub 分离）；Linux 默认 `sink`，macOS 默认 `source`，安装 `abw`/skill |

## 命令速查

```
abx init [--as <hub|node>] [--id <node-id>] [--listen <host:port>] [--advertise <host:port>]
         [--cookie-sync <source|sink|off>] [--dry-run]
abx hub [--id <id>] [--listen <host:port>] [--advertise <host:port>]
abx hub pending | approve <node-id> | revoke <node-id> | nodes
abx node [--id <id>] [--listen <host:port>] [--advertise <host:port>]
abx node hub add <name> <host:port> | list [--json] | remove <name> | cookie <name> on|off
abx node cookie list [--json] | add <name> <hub>/<node_id> | remove <name> | on <name> | off <name>
abx connect --node <id> [--remote <port>] [--local <host:port>] [--hub <name|host:port>] [--once]
         # --local 缺省 127.0.0.1:0（系统分配并打印实际地址）
abx uninstall [--dry-run]
abx sync [--source <source-id>] [--force] [--json]
abx watch [--source <source-id>] [--interval <ms>] [--dry-run] [--json]
abx inject --session <name> | --cdp <url> | --all-managed [--source <source-id>] [--no-sync] [--dry-run] [--json]
abx agentcookie <args...>
abx skill show [--json]      # 只读输出 abx 自身 skill（不落盘、不安装）
abx doctor [--json]
abx status [--json]

abw [--no-cookie-sync] [--strict-cookie-sync] [--cookie-source <source-id>] [--remote [port]] [--node [<hub>/]<id[:port]>] <agent-browser 参数...>
abw skill install [--force] [--dry-run]     # 改版官方 agent-browser skill 并覆盖到 ~/.agents/skills/agent-browser/SKILL.md
abw skill uninstall [--dry-run]
```

所有支持 `--json` 的命令统一输出 envelope：`{ "ok": true, "data": ... }` 或 `{ "ok": false, "error": "..." }`。

## 配置与环境变量

配置文件 `~/.config/abx/config.toml`（`abx init` 首次生成带注释默认值；`ABX_CONFIG` 可覆盖路径）：

```toml
[watch]
interval_ms = 5000
[remote]
# 远程 Chrome 调试默认端口（abw --remote / --node 未指定端口时使用）
port = 9222
[cookie]
max = 3000
[node]
# id = "mac-1"
listen = "127.0.0.1:7940"   # 跨机直连需改为 0.0.0.0:7940
# advertise = "192.168.1.10:7940"
# 节点身份密钥（abx init --as node 自动生成；用于向各 hub 申请加入）
# node_key = "..."
# hub 角色自身使用的网络 token（由 abx init --as hub 生成）
network_token = ""
# cookie 同步角色：source / sink / off（init 按平台自动配置）
# cookie_sync = "source"
# 除 remote.port 与 cookie sink 9998 外额外允许转发的本地端口
# allowed_ports = [9223]
# 可选：agent_browser_path / state_path / sidecar_db / domain_allowlist / domain_blocklist

# 连接的 hub（可多个；用 `abx node hub add` 维护；network_token 审批后自动写回）
# [[node.hubs]]
# name = "win11"
# address = "10.66.0.5:7940"
# network_token = ""

# source 的 cookie 目标节点（用 `abx node cookie` 维护）
# [[node.cookie_targets]]
# name = "win11"       # 本机内唯一别名
# hub = "win11"        # 经由哪个已配置 hub 路由
# node_id = "hub"      # 目标节点 id；"hub" 表示 hub 自身
# enabled = true       # 默认开启，可单独关闭
```

常用环境变量：`ABX_CONFIG`、`ABX_STATE_PATH`、`ABX_SIDECAR_DB`、`ABX_AGENT_BROWSER`、`ABX_AGENTCOOKIE`、`ABX_AGENTCOOKIE_MIRROR`、`ABX_AGENTCOOKIE_ASSET`、`ABX_REMOTE_PORT`、`ABX_WATCH_INTERVAL_MS`、`ABX_NO_COOKIE_SYNC`、`ABX_COOKIE_SOURCE`（等价 `abw --cookie-source`）、`ABX_NODE_ID`、`ABX_NODE_LISTEN`、`ABX_NODE_ADVERTISE`、`AGENT_BROWSER_SESSION`。节点网络 token / `node_key` 不再提供手工环境变量覆盖。

## 排错

- `abx doctor` 显示 `service` warn：容器/WSL 可能没有 systemd user bus，可手动执行提示里的 `systemctl --user daemon-reload` 与 `systemctl --user enable --now <unit>`；systemd 单元内 `PATH` 使用通用默认值，若 `agent-browser` 装在 nvm 等自定义目录，请修改单元里的 `Environment=PATH=...`（或设置 `ABX_AGENT_BROWSER`）。
- `abx agentcookie` 退出 127：未找到托管二进制；source 节点运行 `abx init` 下载，或设置 `ABX_AGENTCOOKIE`（sink 节点不需要 agentcookie）。
- 下载 agentcookie 失败（GitHub https 被拦）：设置 `ABX_AGENTCOOKIE_MIRROR` / `ABX_AGENTCOOKIE_ASSET`，或手动把二进制放到 `~/.local/share/abx/bin/agentcookie-v1.11.0`。
- 登录态没同步：确认 source 节点 `abx node` 为运行态（`launchctl print gui/$(id -u)/com.yinhangfeng.abx-node` 或 `systemctl --user status abx-node`），用 `abx node cookie list` 确认目标 `enabled=on`、所属 hub 的 token 已配置（`abx node hub list`），并确认 target 节点 `cookie_sync = "sink"` 且 `abx-node`（hub 上的 `abx-hub`）/`abx-watch` active；`abx status` 可查看 `cookieSources`、默认 source 与各 source 的 sidecar/state。`abx sync --force` 与 `abx inject --all-managed --dry-run` 可手动验证链路。若使用非默认 source，需要 `abw --cookie-source <source-id>` 和 `abx watch --source <source-id>`；用 `abx sync --source <source-id> --force` 重建对应 state。
- source 推送失败：看 source 的 `abx-node` 日志（导出失败、目标离线、token 未就绪/被拒绝、目标端口未放行）；确认目标节点已通过该 hub 审批、`cookie_sync = "sink"`、sink 9998 自动在白名单中。sink 上 `~/.agentcookie/sources/<source_id>/cookies-plain.db` 应更新；`~/.agentcookie/sources/default` 记录首个成功推送的 source，删除它不会自动重选（如需更换默认 source 可停止服务后手动调整该文件并重跑 `abx sync`）。不同 hub 下若节点 `[node].id` 重复，sink 会把它们视为同一个 source，建议全网 id 唯一。
- 哪些站点无法同步：只同步 cookie，不含 localStorage / IndexedDB；DBSC 绑定会话的站点（如 Google）复制 cookie 无效；`abx skill show` 只读输出内置的 abx 自身 skill（`crates/abx/skills/abx/SKILL.md`，接通机器、使用链路、诊断与边界），不落盘、不安装。`abw skill install` 才会读取官方 agent-browser skill、替换为 `abw` 并追加 abx 扩展，覆盖写入 `~/.agents/skills/agent-browser/SKILL.md`（旧文件备份为 `SKILL.md.bak.<ts>`）；`abx init` 自动执行同一安装。
- 跳过注入的 session：`abx inject --all-managed --dry-run` / `abx watch --dry-run` 的 `skipped` 会显示 `disabled`（`--no-cookie-sync`）、`external`（`--cdp` / `--remote` / `--node`）、`unregistered`、`other-source`（session 注册的 `cookieSource` 与当前 watcher 的 `--source` 不一致）。
- `abw --node` 连不上：先确认节点是否还在等待审批（hub 上 `abx hub pending`，批准 `abx hub approve <id>`；节点日志应提示等待批准）、`abx status` 看对应 hub 的 token 是否已配置、目标节点已运行 `abx node` 且与本机网络可达；临时用 `abx connect --node <id> --hub <hub> --once` 验证隧道，再检查目标 Chrome 是否打开 `chrome://inspect/#remote-debugging` 并开启「Allow remote debugging」。若配置了多个 hub，确认 `--node <hub>/<id>` 或 `abx connect --hub` 选对路由。若报「目标端口不在允许转发列表」，在目标节点 `[node].allowed_ports` 中加入该端口；若日志提示心跳超时/节点离线，检查 hub 与节点间的网络与 `abx-hub` / `abx-node` 服务状态。

## 本地开发

```bash
just check        # fmt-check → clippy → doc → nextest → doctest → deny → typos → taplo
just test         # cargo nextest run --workspace --all-features
just lint
```

当前测试 219 个（`abx-core` 64、`abx` 单元 116、CLI 集成 39）。npm 打包演练（无需登录，仅 dry-run）：

```bash
cd npm/abx-cli && npm pack --dry-run
# 用假 dist 目录演练发布脚本：
bash scripts/publish-npm.sh 0.2.0 /path/to/fake-dist --dry-run
# 演练 crates.io 打包（abx-core + abx）：
bash scripts/publish-cargo.sh --dry-run
```

发布流程（`.github/workflows/release.yml`）：打 `vX.Y.Z` tag → 四平台构建 → 上传 GitHub Release 资产 → `scripts/publish-npm.sh` 发布 4 个平台子包与主包 `abx-cli`（npm 认证使用 GitHub Actions OIDC Trusted Publisher，workflow 文件名 `release.yml`，无需 `NPM_TOKEN`；`0.0.1-alpha` 是最初只用于预留包名和引导 Trusted Publisher 的占位版本，平台包尚未包含真实二进制；预发布版本自动使用 `alpha`/`beta`/`rc` 等 dist-tag，不覆盖 `latest`）→ `scripts/publish-cargo.sh` 按依赖顺序发布 `abx-core` 与 `abx` 到 crates.io（配置了 `CARGO_REGISTRY_TOKEN` 时执行）。
