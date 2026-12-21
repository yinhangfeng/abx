# abx

Agent Browser eXtension Kit — 把 Mac Chrome 的登录态（通过 [agentcookie](https://github.com/mvanhorn/agentcookie)）同步给远端机器上的 [agent-browser](https://github.com/vercel-labs/agent-browser)，并提供节点网络、远程 Chrome、多 session、按需注入与 skill 安装。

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
│ Chrome（常用 profile）        │                  │ agentcookie sink（127.0.0.1:9998）    │
│   └ agentcookie source        │  HTTP 127.0.0.1  │   └ sidecar: ~/.agentcookie/          │
│       sink.url=:9999          │ ───────────────▶ │       cookies-plain.db                │
│   └ abx node 本地转发 :9999   │   节点网络隧道    │ abx sync   → ~/.cache/abx/state.json  │
└──────────────────────────────┘                  │ abx watch  → 给活跃 managed session    │
┌──────────────────────────────┐   节点网络隧道    │             增量注入 CDP cookie       │
│ Chrome 调试端口 9222（可选）   │ ◀──────────────▶ │ abw <args> → agent-browser（带 --state）│
└──────────────────────────────┘  abw --node ...  └──────────────────────────────────────┘
```

- 各机器各执行一次 `abx init`：hub 自动生成内部网络 token，node 本地生成 `node_key` 向 hub 申请加入，管理员在 hub 上 `abx hub approve <节点id>` 后自动上线，无需手工分发 token。
- cookie 同步与远程 Chrome 都复用节点网络：hub / Linux node 默认是 cookie sink，macOS node 默认是 cookie source；远程 Chrome 直接用 `abw --node <节点id>`，不再需要 SSH 反向隧道。
- 默认 `abw ...` 会先刷新 `state.json`，并在启动新浏览器时传入 `--state`；之后由 `abx watch` 在 sidecar 变化时给已注册的 managed session 增量注入。
- `abw --no-cookie-sync`、`ABX_NO_COOKIE_SYNC=1`、`--cdp` / `--remote` / `--node` 启动的 session 不会被注入。

## 节点网络（hub / node / connect）

每台机器都是节点，其中一个固定地址节点作为 `hub`（hub 自身也是普通节点，并且默认同时作为 cookie sink）；所有节点主动连接 hub 注册。连接目标节点时优先直连其公告地址，直连失败（NAT / 防火墙 / 不同网段）自动经 hub 中继，运行期不依赖 SSH。局域网或 WireGuard 虚拟网络下体验最佳。

```bash
# 1) 在固定地址节点（如 10.66.0.5）初始化 hub：
#    自动取主机名作 id、自动生成内部网络 token、默认监听 0.0.0.0:7940，并默认启用 cookie sink
abx init --as hub
# 可选覆盖：--id hub-1 --listen 0.0.0.0:7940 --advertise 10.66.0.5:7940

# 2) 在 Mac（或其他机器）初始化为 node：本地自动生成 node_key，无需手工复制 token
abx init --as node --hub 10.66.0.5:7940
# 可选覆盖：--id mac-1 --listen 0.0.0.0:7940 --advertise 10.66.0.1:7940
# cookie 同步默认按平台自动选择：macOS node = source（转发到 hub），Linux node = sink；
# 可用 --cookie-sync source|sink|off 覆盖，--cookie-target <节点id> 指定 source 的转发目标（默认 hub）

# 3) 在 hub 机器上查看并批准新节点；批准后节点自动获取网络 token 并上线
abx hub pending
abx hub approve mac-1
abx hub nodes          # 查看全部登记节点（pending / approved / revoked）

# 4) 任意节点上：把远端节点的 Chrome 端口转发到本地
abx connect --node mac-1 --local 127.0.0.1:9222
abx connect --node mac-1 --remote 9222 --local 127.0.0.1:9223 --once

# 5) 任意节点上的 abw 直接连任意节点的 Chrome（本地起临时转发，再展开为 --cdp <本地端口> --pin-tab）
abw --node mac-1 open https://example.com
abw --node mac-1:9333 --session s1 open https://example.com
```

- 配置在 `~/.config/abx/config.toml` 的 `[node]`：`id` / `listen` / `advertise` / `hub` / `node_key` / `network_token` / `cookie_sync` / `cookie_target` / `allowed_ports`；`abx init --as hub|node` 会自动写入并安装常驻服务（macOS LaunchAgent，Linux systemd user unit：`abx-hub.service` / `abx-node.service`，以及 cookie 侧的 `agentcookie-sink.service` / `abx-watch.service`）。
- **免 token 审批入网**：`abx init --as node` 在本地用 CSPRNG 生成 `node_key`（不打印、不回显），node 启动后自动向 hub 发送 `Enroll` 申请；hub 把申请记入 `~/.local/share/abx/hub-nodes.json`（0600，仅保存密钥 SHA-256 摘要）并保持 `pending`。在 hub 执行 `abx hub approve <节点id>` 后，节点下次重试自动拿到网络 token 并原子写回 `[node].network_token`，随后正常上线。hub 首次初始化自动生成 32 字节随机网络 token（只保存在 0600 配置，不打印）；未登记/未批准的节点即使拿到共享 token 也不能注册。`abx hub revoke <节点id>` 会吊销节点（拒绝重新入网/注册，在线连接 5 秒内断开）并轮换共享 token，其他已批准节点会自动用 `node_key` 重新获取新 token。
- **cookie 同步统一到节点网络**：hub 与 Linux node 默认 `cookie_sync = "sink"`，安装 `agentcookie sink`（只监听 `127.0.0.1:9998`）与 `abx watch`；macOS node 默认 `cookie_sync = "source"`，安装 agentcookie source（`source.yaml` 的 `sink.url` 自动指向本地 `http://127.0.0.1:9999`），由 `abx node` 常驻进程把本地 9999 经节点网络转发到目标节点（默认 hub 自身，可用 `--cookie-target <节点id>` 指定其他 sink 节点）。目标 sink 节点的 9998 端口会自动加入允许转发列表，不需要手工 `--sink-url`、relay 或开放公网端口。`security.shared_secret` 由节点网络共享 token 通过域分离 SHA-256 自动派生（64 位 hex），由 abx 写入 source/sink 两侧，无需手工复制或配对；新节点在 hub 批准前只安装 cookie 服务单元/plist，并停止、持久化禁用可能残留的 abx 托管旧 cookie 服务（macOS 使用 `launchctl bootout` + `launchctl disable`，重启/重新登录不会自动拉起；非 abx 管理的同名服务不动），批准拿到 network token 后自动写入密钥、重新启用并重启对应 cookie 服务；切换 `hub↔node`、`source↔sink` 或 `cookie_sync=off` 时会停止并清理不再需要的 abx 托管旧服务，token 轮换时自动同步更新。`source.yaml` / `sink.yaml` 的其他用户字段保留，但 `source.yaml` 的 `sink.url`、`sink.yaml` 的 `listen.addr` 与 `security.shared_secret` 会收敛到 abx 管理的值（改动前备份 `*.bak.<ts>`）。
- hub、node 的常驻命令分别是 `abx hub`、`abx node`；`--node` 的 hub/token 取 `[node].hub` / `[node].network_token`（可用 `ABX_NODE_HUB` 覆盖 hub 地址）。
- 默认值：`--id` 缺省取配置 `[node].id`，再缺省取净化后的主机名；**hub 默认监听 `0.0.0.0:7940`**，**node 默认监听 `127.0.0.1:7940`**（只回环；跨机直连需显式 `--listen 0.0.0.0:7940` 或 `[node].listen`，即使只监听回环仍可通过 hub 中继访问 node）。`--advertise` 可省略，节点注册时缺省由 hub 使用来源 IP + 监听端口推断；监听非回环地址时启动日志会给出明文协议提醒。
- 直连：连接方先向 hub 查询目标节点公告地址，尝试直接连接目标节点的监听端口（900ms 超时），失败则改为 hub 中继；hub 自身作为目标时同样适用（`cookie_target = "hub"` 即指向 hub 自身）。hub 会校验节点注册时自报的 `advertise` 必须是合法 `host:port`。
- **目标端口白名单**：默认只允许转发 `remote.port`（默认 9222），以及 cookie sink 节点自动允许的 9998；其他端口需在 `[node].allowed_ports` 显式列出（如 `allowed_ports = [9223]`），目标节点与 hub 都会校验，端口 0 永远拒绝。
- **心跳与快速失败**：控制连接每 10s 互发 Ping/Pong，35s 无消息即判定离线（节点按 2s→30s 指数退避 + 抖动重连）；目标端口不在白名单或本机不可达会立即回传错误，不等待 15s 中继超时。
- **`--node` 参数互斥**：不能与 `--remote` / `--cdp` / `--auto-connect` / `--pin-tab` 同时使用（退出码 2）。
- 安全：节点控制协议与转发连接都校验审批后下发的共享 token（不可为空、常量时间比较）；`node_key` 与 `network_token` 只保存在 0600 配置文件，不打印到日志/状态/报错；审批注册表只存密钥摘要并加锁原子写；控制/数据协议为**明文 TCP，无 TLS**，仅应在可信局域网或 WireGuard 内使用。并发连接上限 256，同一 IP 60s 内鉴权失败 10 次封禁 30s。不再提供 `--token` 命令行参数或手工 token 环境变量，避免 token 出现在 argv。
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
- `agentcookie`：由 `abx init` 自动下载官方 `.tar.gz`、解压并托管到 `~/.local/share/abx/bin/agentcookie-v1.11.0`（sha256 校验；macOS 额外 `codesign --verify --deep --strict`）。GitHub 不可达时可设置 `ABX_AGENTCOOKIE_MIRROR`（镜像目录，直接拼文件名）或 `ABX_AGENTCOOKIE_ASSET`；已有二进制可直接用 `ABX_AGENTCOOKIE=/path/to/agentcookie`。

## 快速开始（各机器初始化一次即可）

1. 在固定地址机器（通常是 Linux 服务器）初始化 hub：

```bash
npm install -g abx-cli
abx init --as hub            # 自动取主机名、生成内部 token、监听 0.0.0.0:7940，并默认启用 cookie sink
```

2. 需要同步 cookie 的 Linux 节点（如 n37）初始化 node：

```bash
abx init --as node --hub 10.66.0.5:7940
# 默认 cookie_sync=sink：写入 127.0.0.1:9998 的 sink.yaml 与 agentcookie-sink / abx-watch / abx-node systemd user 单元
```

3. Mac 初始化 node（默认自动成为 cookie source）：

```bash
abx init --as node --hub 10.66.0.5:7940
# 默认 cookie_sync=source：source.yaml 的 sink.url 自动指向 http://127.0.0.1:9999，由 abx node 经节点网络转发到 hub（或 --cookie-target 指定的节点）
# 生成 ~/Library/LaunchAgents/{com.yinhangfeng.agentcookie-source,com.yinhangfeng.abx-node}.plist（source 含 --skip-local-storage）
```

4. 在 hub 上批准新节点，随后节点自动拿到网络 token 并上线：

```bash
abx hub pending
abx hub approve mac-1
abx hub approve n37
```

`sink.yaml` 由 abx 生成/收敛（`listen.addr: 127.0.0.1:9998`、`live_cdp.enabled: false`、`skip_chrome_sqlite: true`、`security.shared_secret`）；`source.yaml` 的 `security.shared_secret` 与之相同，均由节点网络 token 自动派生。新节点首次 init 时尚未获得 token，`shared_secret` 暂为空，cookie 服务只安装并停止旧服务、不启动；hub 批准后 `abx node` 自动写入派生值、启用并启动 `agentcookie-source` / `agentcookie-sink`（改动前备份 `*.bak.<ts>`）。

5. 远端使用（在 Linux sink 节点上）：

```bash
abx sync                                        # sidecar → ~/.cache/abx/state.json（幂等）
abx watch                                       # 常驻监听 sidecar 变化并增量注入
SESSION="$(abw session id --scope worktree)"    # 每个 worktree 独立 session
abw --session "$SESSION" open https://example.com   # 默认同步 cookie 并注入 --state
abx inject --session "$SESSION" --no-sync       # 手动向单个 session 注入一次
abx inject --all-managed --dry-run              # 只列出将要注入的 managed session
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
abx doctor [--json]      # config / agent-browser / agentcookie / sidecar / state / registry / service / node / skill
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
| `hub` | 任意（通常 Linux） | 节点网络 hub：自动生成/保留内部网络 token，安装 `abx hub` 常驻服务，并默认启用 `cookie_sync = "sink"`（写 `sink.yaml`、装 `agentcookie-sink` + `abx-watch`），安装 `abw`/skill |
| `node` | 任意 | 节点网络普通节点：生成 `node_key`、写入 hub 地址，安装 `abx node` 常驻服务；Linux 默认 `sink`，macOS 默认 `source`，安装 `abw`/skill |

## 命令速查

```
abx init [--as <hub|node>] [--id <node-id>] [--listen <host:port>] [--advertise <host:port>]
         [--hub <host:port>] [--cookie-sync <source|sink|off>] [--cookie-target <node-id>] [--dry-run]
abx hub [--id <id>] [--listen <host:port>] [--advertise <host:port>]
abx hub pending | approve <node-id> | revoke <node-id> | nodes
abx node [--id <id>] [--listen <host:port>] [--advertise <host:port>] [--hub <host:port>]
abx connect --node <id> [--remote <port>] [--local <host:port>] [--hub <host:port>] [--once]
         # --local 缺省 127.0.0.1:0（系统分配并打印实际地址）
abx uninstall [--dry-run]
abx sync [--force] [--json]
abx watch [--interval <ms>] [--dry-run] [--json]
abx inject --session <name> | --cdp <url> | --all-managed [--no-sync] [--dry-run] [--json]
abx agentcookie <args...>
abx skill show [--json]      # 只读输出 abx 自身 skill（不落盘、不安装）
abx doctor [--json]
abx status [--json]

abw [--no-cookie-sync] [--strict-cookie-sync] [--remote [port]] [--node <id[:port]>] <agent-browser 参数...>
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
# hub = "10.66.0.5:7940"
# 节点身份密钥（abx init --as node 自动生成；用于向 hub 申请加入）
# node_key = "..."
# 节点网络 token（hub 审批后由守护进程自动写回，无需手工填写）
network_token = ""
# cookie 同步角色：source / sink / off（init 按平台自动配置）
# cookie_sync = "source"
# source 的转发目标节点 id；hub 表示 hub 自身
cookie_target = "hub"
# 除 remote.port 与 cookie sink 9998 外额外允许转发的本地端口
# allowed_ports = [9223]
# 可选：agent_browser_path / state_path / sidecar_db / domain_allowlist / domain_blocklist
```

常用环境变量：`ABX_CONFIG`、`ABX_STATE_PATH`、`ABX_SIDECAR_DB`、`ABX_AGENT_BROWSER`、`ABX_AGENTCOOKIE`、`ABX_AGENTCOOKIE_MIRROR`、`ABX_AGENTCOOKIE_ASSET`、`ABX_REMOTE_PORT`、`ABX_WATCH_INTERVAL_MS`、`ABX_NO_COOKIE_SYNC`、`ABX_NODE_ID`、`ABX_NODE_LISTEN`、`ABX_NODE_ADVERTISE`、`ABX_NODE_HUB`、`AGENT_BROWSER_SESSION`。节点网络 token / `node_key` 不再提供手工环境变量覆盖。

## 排错

- `abx doctor` 显示 `service` warn：容器/WSL 可能没有 systemd user bus，可手动执行提示里的 `systemctl --user daemon-reload` 与 `systemctl --user enable --now <unit>`；systemd 单元内 `PATH` 使用通用默认值，若 `agent-browser` 装在 nvm 等自定义目录，请修改单元里的 `Environment=PATH=...`（或设置 `ABX_AGENT_BROWSER`）。
- `abx agentcookie` 退出 127：未找到托管二进制，运行 `abx init` 下载，或设置 `ABX_AGENTCOOKIE`。
- 下载 agentcookie 失败（GitHub https 被拦）：设置 `ABX_AGENTCOOKIE_MIRROR` / `ABX_AGENTCOOKIE_ASSET`，或手动把二进制放到 `~/.local/share/abx/bin/agentcookie-v1.11.0`。
- 登录态没同步：确认 Mac 上 `com.yinhangfeng.agentcookie-source` 与 `com.yinhangfeng.abx-node` 两个 LaunchAgent 已加载（`launchctl print gui/$(id -u)/...`）；确认目标节点 `cookie_sync = "sink"` 且 `agentcookie-sink` / `abx-watch` / `abx-node` 为 `active`；`abx status` 中查看 `node` 行的 `token` / `cookie_sync` / `cookie_target`，并确认 source 的 `source.yaml` 中 `sink.url` 为 `http://127.0.0.1:9999`，且 source/sink 的 `security.shared_secret` 一致（均由各自 `[node].network_token` 派生；若刚审批完，可重启 `abx-node`/`abx-hub` 或确认日志中已自动更新）；`abx sync --force` 与 `abx inject --all-managed --dry-run` 可手动验证链路。
- 哪些站点无法同步：只同步 cookie，不含 localStorage / IndexedDB；DBSC 绑定会话的站点（如 Google）复制 cookie 无效；`abx skill show` 只读输出内置的 abx 自身 skill（`crates/abx/skills/abx/SKILL.md`，接通机器、使用链路、诊断与边界），不落盘、不安装。`abw skill install` 才会读取官方 agent-browser skill、替换为 `abw` 并追加 abx 扩展，覆盖写入 `~/.agents/skills/agent-browser/SKILL.md`（旧文件备份为 `SKILL.md.bak.<ts>`）；`abx init` 自动执行同一安装。
- 跳过注入的 session：`abx inject --all-managed --dry-run` / `abx watch --dry-run` 的 `skipped` 会显示 `disabled`（`--no-cookie-sync`）、`external`（`--cdp` / `--remote` / `--node`）、`unregistered`。
- `abw --node` 连不上：先确认节点是否还在等待审批（hub 上 `abx hub pending`，批准 `abx hub approve <id>`；节点日志应提示等待批准）、`abx status` 看 `node` 行 token 是否已配置、目标节点已运行 `abx node` 且与本机网络可达；临时用 `abx connect --node <id> --once` 验证隧道，再检查目标 Chrome 是否打开 `chrome://inspect/#remote-debugging` 并开启「Allow remote debugging」。若报「目标端口不在允许转发列表」，在目标节点 `[node].allowed_ports` 中加入该端口；若日志提示心跳超时/节点离线，检查 hub 与节点间的网络与 `abx-hub` / `abx-node` 服务状态。
- cookie source 转发失败：确认 `cookie_target` 指向的节点存在且已批准、其 `cookie_sync` 为 `sink`（hub 默认是 sink），并查看 source 机器上 `abx-node` 日志与 `agentcookie-source.log`。

## 本地开发

```bash
just check        # fmt-check → clippy → doc → nextest → doctest → deny → typos → taplo
just test         # cargo nextest run --workspace --all-features
just lint
```

当前测试共 209 个（`abx-core` 61、`abx` 单元 113、CLI 集成 35）。npm 打包演练（无需登录，仅 dry-run）：

```bash
cd npm/abx-cli && npm pack --dry-run
# 用假 dist 目录演练发布脚本：
bash scripts/publish-npm.sh 0.2.0 /path/to/fake-dist --dry-run
# 演练 crates.io 打包（abx-core + abx）：
bash scripts/publish-cargo.sh --dry-run
```

发布流程（`.github/workflows/release.yml`）：打 `vX.Y.Z` tag → 四平台构建 → 上传 GitHub Release 资产 → `scripts/publish-npm.sh` 发布 4 个平台子包与主包 `abx-cli`（npm 认证使用 GitHub Actions OIDC Trusted Publisher，workflow 文件名 `release.yml`，无需 `NPM_TOKEN`；`0.0.1-alpha` 是最初只用于预留包名和引导 Trusted Publisher 的占位版本，平台包尚未包含真实二进制；预发布版本自动使用 `alpha`/`beta`/`rc` 等 dist-tag，不覆盖 `latest`）→ `scripts/publish-cargo.sh` 按依赖顺序发布 `abx-core` 与 `abx` 到 crates.io（配置了 `CARGO_REGISTRY_TOKEN` 时执行）。
