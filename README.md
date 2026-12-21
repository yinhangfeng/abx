# abx

Agent Browser eXtension Kit — 把 Mac Chrome 的登录态（通过 [agentcookie](https://github.com/mvanhorn/agentcookie)）同步给远端机器上的 [agent-browser](https://github.com/vercel-labs/agent-browser)，并提供多 session、按需注入、远程 Chrome 隧道与 skill 安装。

> 状态：**v0.1（M0–M6）+ v0.2 节点网络已实现**：全部 CLI 子命令（含 `hub` / `node` / `connect`）与 `abw --node` 已实现，校验链（fmt / clippy / rustdoc / test）通过。agentcookie source/sink 对称化、push 事件触发注入等后续方向见 [docs/DEV_PLAN.md](docs/DEV_PLAN.md)。
>
> 产品需求见 [docs/PRD.md](docs/PRD.md)，实现契约与架构见 [docs/DESIGN.md](docs/DESIGN.md)，开发计划见 [docs/DEV_PLAN.md](docs/DEV_PLAN.md)，决策记录见 [docs/adr/](docs/adr/)，开发约定见 [AGENTS.md](AGENTS.md)。

## 两个命令

- `abx`：初始化、sync、watch、inject、relay、remote 隧道、节点网络（hub/node/connect）、agentcookie 包装、skill 安装、doctor/status
- `abw`：agent-browser wrapper（默认注入同步后的 cookie state，可 `--no-cookie-sync` 关闭；`--remote` 连接指定 Chrome；`--node` 经节点网络连接任意节点的 Chrome）

## 工作原理

```
Mac（source）                                       远端 Linux（sink，如 n37）
┌──────────────────────────────┐                  ┌──────────────────────────────────────┐
│ Chrome（常用 profile）        │   HTTPS POST     │ agentcookie sink（127.0.0.1:9998）    │
│   └ agentcookie source        │ ───────────────▶ │   └ sidecar: ~/.agentcookie/          │
│     （LaunchAgent 保活）       │   via relay/ssh  │       cookies-plain.db                │
└──────────────────────────────┘                  │ abx sync   → ~/.cache/abx/state.json  │
┌──────────────────────────────┐   ssh -R 9222    │ abx watch  → 给活跃 managed session    │
│ Chrome 调试端口 9222（可选）   │ ◀──────────────▶ │             增量注入 CDP cookie       │
└──────────────────────────────┘   abx remote up  │ abw <args> → agent-browser（带 --state）│
                                                  └──────────────────────────────────────┘
```

- 默认 `abw ...` 会先刷新 `state.json`，并在启动新浏览器时传入 `--state`；之后由 `abx watch` 在 sidecar 变化时给已注册的 managed session 增量注入。
- `abw --no-cookie-sync`、`ABX_NO_COOKIE_SYNC=1`、`--cdp` / `--remote` 启动的 session 不会被注入。

## 节点网络（hub / node / connect）

v0.2 增加一张始终保持连接的节点网络：每个安装同一套 `abx` 的机器都是节点，其中一个固定地址节点作为 `hub`（hub 自身也是普通节点）；所有节点主动连接 hub 注册。连接目标节点时优先直连其公告地址，直连失败（NAT / 防火墙 / 不同网段）自动经 hub 中继，运行期不依赖 SSH。局域网或 WireGuard 虚拟网络下体验最佳。

```bash
# 1) 在固定地址节点（如 10.66.0.5）初始化 hub：自动取主机名作 id、自动生成随机 token、默认监听 0.0.0.0:7940
abx init --as hub
# 可选覆盖：--id hub-1 --token <shared-token> --listen 0.0.0.0:7940 --advertise 10.66.0.5:7940

# 2) 在 Mac（或其他机器）初始化为 node：本地自动生成 node_key，无需手工复制 token
abx init --as node --hub 10.66.0.5:7940
# 可选覆盖：--id mac-1 --listen 0.0.0.0:7940 --advertise 10.66.0.1:7940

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

- 配置在 `~/.config/abx/config.toml` 的 `[node]`：`id` / `listen` / `advertise` / `hub` / `node_key` / `token` / `allowed_ports`；`abx init --as hub|node` 会自动写入并安装常驻服务（macOS LaunchAgent，Linux systemd user unit `abx-hub.service` / `abx-node.service`）。
- **免 token 审批入网**：`abx init --as node` 在本地用 CSPRNG 生成 `node_key`（不打印、不回显），node 启动后自动向 hub 发送 `Enroll` 申请；hub 把申请记入 `~/.local/share/abx/hub-nodes.json`（0600，仅保存密钥 SHA-256 摘要）并保持 `pending`。在 hub 执行 `abx hub approve <节点id>` 后，节点下次重试自动拿到网络 token 并原子写回 `[node].token`，随后正常上线；手动配置 `--token` 的旧节点继续兼容。`abx hub revoke <节点id>` 会吊销节点（拒绝重新入网/注册，在线连接 5 秒内断开）并轮换共享 token，其他已批准节点会自动用 `node_key` 重新获取新 token。
- hub、node 的常驻命令分别是 `abx hub`、`abx node`；`--node` 的 hub/token 取 `[node].hub` / `[node].token`（可用 `ABX_NODE_HUB` / `ABX_NODE_TOKEN` 覆盖），目标端口默认 `remote.port`（9222）。
- 默认值：`--id` 缺省取配置 `[node].id`，再缺省取净化后的主机名；hub 首次未提供 token 且 `[node].token` 为空时自动生成 32 字节随机 token 并打印一次（再次执行保留已有 token）；**hub 默认监听 `0.0.0.0:7940`**，**node 默认监听 `127.0.0.1:7940`**（只回环；跨机直连需显式 `--listen 0.0.0.0:7940` 或 `[node].listen`，即使只监听回环仍可通过 hub 中继访问 node）。`--advertise` 可省略，节点注册时缺省由 hub 使用来源 IP + 监听端口推断；监听非回环地址时启动日志会给出明文协议提醒。
- 直连：连接方先向 hub 查询目标节点公告地址，尝试直接连接目标节点的监听端口（900ms 超时），失败则改为 hub 中继；hub 自身作为目标时同样适用。hub 会校验节点注册时自报的 `advertise` 必须是合法 `host:port`。
- **目标端口白名单**：默认只允许转发 `remote.port`（默认 9222）；其他端口需在 `[node].allowed_ports` 显式列出（如 `allowed_ports = [9223]`），目标节点与 hub 都会校验，端口 0 永远拒绝。
- **心跳与快速失败**：控制连接每 10s 互发 Ping/Pong，35s 无消息即判定离线（节点按 2s→30s 指数退避 + 抖动重连）；目标端口不在白名单或本机不可达会立即回传错误，不等待 15s 中继超时。
- **`--node` 参数互斥**：不能与 `--remote` / `--cdp` / `--auto-connect` / `--pin-tab` 同时使用（退出码 2）。
- 安全：节点控制协议与转发连接都校验 node_key 审批后下发的共享 token（不可为空、常量时间比较）；`node_key` 与 token 只保存在 0600 配置文件，不打印到日志/状态/报错；审批注册表只存密钥摘要并加锁原子写；控制/数据协议为**明文 TCP，无 TLS**，仅应在可信局域网或 WireGuard 内使用。并发连接上限 256，同一 IP 60s 内鉴权失败 10 次封禁 30s。`--token` 会出现在本机进程 argv 中，注意本机多用户环境，可用配置文件 / `ABX_NODE_TOKEN`。
- 卸载：`abx init --as hub|node` 会为旧版无 `# managed by abx` 标记的配置补上标记；`abx uninstall` 只删除带标记的配置/服务，避免 `[node].token` 残留。macOS 安装服务前会自动创建 `~/.abx` 日志目录。
- 节点角色与 agentcookie source/sink 相互独立：同一台机器可先 `abx init --as hub|node`，再执行 `abx init --as source|sink` 叠加 cookie 同步能力。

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

## 快速开始（Mac source + n37 sink）

### 1. 远端（n37）初始化 sink

在 n37 上：

```bash
npm install -g abx-cli
abx init --as sink            # 写入 ~/.config/agentcookie/sink.yaml 与 ~/.config/systemd/user/{agentcookie-sink,abx-relay,abx-watch}.service
```

旧版 sink 流程也可以从 Mac 通过 SSH 一键完成（要求远端 Node.js >= 22 与 npm；会执行 `npm install -g abx-cli && abx init --as sink`）。节点网络不依赖该命令，推荐各机器分别执行 `abx init --as node --hub <hub>` 并在 hub 上 `abx hub approve`：

```bash
abx remote setup n37                 # 旧版 sink 兼容命令；可先加 --dry-run 查看将要执行的命令
```

`sink.yaml` 由 abx 生成（`listen.addr: 127.0.0.1:9998`、`live_cdp.enabled: false`、`skip_chrome_sqlite: true`）；`shared_secret` / 配对等字段请按 agentcookie 文档补充，重复执行 `abx init` 不会覆盖已有字段（有改动前会备份 `sink.yaml.bak.<ts>`）。

如果 `--as sink-only`，只生成 `abx-relay.service` 与 `abx-watch.service`，不写 `sink.yaml`（适用于 sink 已在别处运行）。

### 2. Mac（source）初始化

```bash
abx init --as source --sink-url http://<sink-可达地址>:9999
```

会写入 `~/.config/agentcookie/source.yaml`（已有则保留，缺 `--sink-url` 时跳过并警告）、生成 `~/Library/LaunchAgents/com.yinhangfeng.agentcookie-source.plist`（含 `--skip-local-storage`，避免 localStorage 过大导致同步超时）、安装 `abw` 到 `~/.local/bin/abw`，并安装改版 skill 到 `~/.agents/skills/agent-browser/SKILL.md`。`abx init` 不带 `--as` 时按系统推断：macOS → `source`，Linux → `sink`；另有 `sink-only`、`runner`。

### 3. 远端使用

```bash
abx sync                                        # sidecar → ~/.cache/abx/state.json（幂等）
abx watch                                       # 常驻监听 sidecar 变化并增量注入
SESSION="$(abw session id --scope worktree)"    # 每个 worktree 独立 session
abw --session "$SESSION" open https://example.com   # 默认同步 cookie 并注入 --state
abx inject --session "$SESSION" --no-sync       # 手动向单个 session 注入一次
abx inject --all-managed --dry-run              # 只列出将要注入的 managed session
```

### 4. 远程使用 Mac 上的 Chrome（可选）

在 Mac Chrome 打开 `chrome://inspect/#remote-debugging` 并开启「Allow remote debugging」，然后：

```bash
abx remote up --host n37        # 本机 127.0.0.1:9222 不可连会报错提示；后台 setsid 看护循环，断线 3 秒重连
abx remote status --json        # {pid,running,host,port,logPath,pidPath}
abx remote down
```

远端使用：

```bash
abw --remote open https://example.com   # 展开为 --cdp 9222 --pin-tab，连接 Mac Chrome
# 或 abw --remote 9333 ... / ABX_REMOTE_PORT=9333
```

### 5. 诊断、状态与卸载

```bash
abx doctor [--json]      # config / agent-browser / agentcookie / sidecar / state / registry / service / port / node / remote / skill
abx status [--json]      # state/sidecar 时间与数量、managed session 数、最后注入时间、remote、skill
abx skill install [--name <name>] [--force] [--dry-run]
abx skill uninstall [--name <name>] [--dry-run]
abx uninstall [--dry-run]   # 仅删除带 # managed by abx 标记的文件/服务单元；技能有备份则恢复
```

## 角色说明

| 角色 | 平台 | 作用 |
| --- | --- | --- |
| `source` | macOS | 读取 Chrome Cookies、运行 agentcookie source（LaunchAgent）、安装 `abw` 与改版 skill |
| `sink` | Linux | 写 `sink.yaml` + 3 个 systemd user 单元（agentcookie sink、abx relay、abx watch），并安装 `abw` 与改版 skill |
| `sink-only` | Linux | 只装 `abx-relay` + `abx-watch`（sink 已在别处运行），并安装 `abw` 与改版 skill |
| `runner` | 任意 | 只写默认配置、安装 `abw`/skill（以及运行 `abx agentcookie ...` 前由用户自行准备），不安装常驻服务 |
| `hub` | 任意 | 节点网络 hub：写入 `[node]`、安装 `abx hub` 常驻服务（macOS LaunchAgent / Linux systemd）、`abw`/skill |
| `node` | 任意 | 节点网络普通节点：写入 `[node]`（含 hub）、安装 `abx node` 常驻服务、`abw`/skill |

## 命令速查

```
abx init [--as <source|sink|sink-only|runner|hub|node>] [--sink-url <url>]
         [--id <node-id>] [--listen <host:port>] [--advertise <host:port>]
         [--hub <host:port>] [--token <token>] [--dry-run]
abx hub [--id <id>] [--listen <host:port>] [--advertise <host:port>] [--token <token>]
abx hub pending | approve <node-id> | revoke <node-id> | nodes
abx node [--id <id>] [--listen <host:port>] [--advertise <host:port>]
         [--hub <host:port>] [--token <token>]
abx connect --node <id> [--remote <port>] [--local <host:port>] [--hub <host:port>] [--token <token>] [--once]
         # --local 缺省 127.0.0.1:0（系统分配并打印实际地址）
abx uninstall [--dry-run]
abx sync [--force] [--json]
abx watch [--interval <ms>] [--dry-run] [--json]
abx inject --session <name> | --cdp <url> | --all-managed [--no-sync] [--dry-run] [--json]
abx relay [--listen host:port] [--target host:port]
abx remote up [--host <ssh-host>] [--port <port>]
abx remote status [--host <ssh-host>] [--port <port>] [--json]
abx remote down [--host <ssh-host>] [--port <port>]
abx remote setup <ssh-host> [--dry-run]
abx remote uninstall <ssh-host>
abx agentcookie <args...>
abx skill install [--name <name>] [--force] [--dry-run]
abx skill uninstall [--name <name>] [--dry-run]
abx doctor [--json]
abx status [--json]

abw [--no-cookie-sync] [--strict-cookie-sync] [--remote [port|host:port]] [--node <id[:port]>] <agent-browser 参数...>
```

所有支持 `--json` 的命令统一输出 envelope：`{ "ok": true, "data": ... }` 或 `{ "ok": false, "error": "..." }`。

## 配置与环境变量

配置文件 `~/.config/abx/config.toml`（`abx init` 首次生成带注释默认值；`ABX_CONFIG` 可覆盖路径）：

```toml
[watch]
interval_ms = 5000
[relay]
listen = "127.0.0.1:9999"
target = "127.0.0.1:9998"
[remote]
# host = "n37"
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
# 共享 token（hub 审批后由守护进程自动写回，通常无需手工填写）
token = ""
# 除 remote.port 外额外允许转发的本地端口（默认只允许 remote.port / 9222）
# allowed_ports = [9223]
# 可选：agent_browser_path / state_path / sidecar_db / domain_allowlist / domain_blocklist
```

常用环境变量：`ABX_CONFIG`、`ABX_STATE_PATH`、`ABX_SIDECAR_DB`、`ABX_AGENT_BROWSER`、`ABX_AGENTCOOKIE`、`ABX_AGENTCOOKIE_MIRROR`、`ABX_AGENTCOOKIE_ASSET`、`ABX_REMOTE_HOST`、`ABX_REMOTE_PORT`、`ABX_WATCH_INTERVAL_MS`、`ABX_RELAY_LISTEN`、`ABX_RELAY_TARGET`、`ABX_NO_COOKIE_SYNC`、`ABX_NODE_ID`、`ABX_NODE_LISTEN`、`ABX_NODE_ADVERTISE`、`ABX_NODE_HUB`、`ABX_NODE_TOKEN`、`ABX_NODE_KEY`、`AGENT_BROWSER_SESSION`。

## 排错

- `abx remote up` 报 `127.0.0.1:9222 不可连`：先在 Chrome 打开 `chrome://inspect/#remote-debugging` 并勾选「Allow remote debugging」；确认端口与 `[remote].port` / `--port` 一致。
- `abx doctor` 显示 `service` warn：容器/WSL 可能没有 systemd user bus，可手动执行提示里的 `systemctl --user daemon-reload` 与 `systemctl --user enable --now <unit>`；systemd 单元内 `PATH` 使用通用默认值，若 `agent-browser` 装在 nvm 等自定义目录，请修改单元里的 `Environment=PATH=...`（或设置 `ABX_AGENT_BROWSER`）。
- `abx agentcookie` 退出 127：未找到托管二进制，运行 `abx init` 下载，或设置 `ABX_AGENTCOOKIE`。
- 下载 agentcookie 失败（GitHub https 被拦）：设置 `ABX_AGENTCOOKIE_MIRROR` / `ABX_AGENTCOOKIE_ASSET`，或手动把二进制放到 `~/.local/share/abx/bin/agentcookie-v1.11.0`。
- 登录态没同步：确认 Mac 上 LaunchAgent 已加载（`launchctl print gui/$(id -u)/com.yinhangfeng.agentcookie-source`）、n37 上 sink/relay/watch 三个 unit 为 `active`、`abx status` 中 `state`/`sidecar` 时间在更新；`abx sync --force` 与 `abx inject --all-managed --dry-run` 可手动验证链路。
- 哪些站点无法同步：只同步 cookie，不含 localStorage / IndexedDB；DBSC 绑定会话的站点（如 Google）复制 cookie 无效；`abx skill` 安装的 `agent-browser` skill 中「abx 扩展」章节有完整说明。
- 跳过注入的 session：`abx inject --all-managed --dry-run` / `abx watch --dry-run` 的 `skipped` 会显示 `disabled`（`--no-cookie-sync`）、`external`（`--cdp` / `--remote` / `--node`）、`unregistered`。
- `abw --node` 连不上：先确认新节点是否还在等待审批（hub 上 `abx hub pending`，批准 `abx hub approve <id>`；节点日志应提示等待批准）、`abx status` 看 `node` 行 token 是否已配置、目标节点已运行 `abx node` 且与本机网络可达；临时用 `abx connect --node <id> --once` 验证隧道，再检查目标 Chrome 是否开启远程调试端口。若报「目标端口不在允许转发列表」，在目标节点 `[node].allowed_ports` 中加入该端口；若日志提示心跳超时/节点离线，检查 hub 与节点间的网络与 `abx-hub` / `abx-node` 服务状态。

## 本地开发

```bash
just check        # fmt-check → clippy → doc → nextest → doctest → deny → typos → taplo
just test         # cargo nextest run --workspace --all-features
just lint
```

当前测试共 209 个（`abx-core` 61、`abx` 单元 111、CLI 集成 37）。npm 打包演练（无需登录，仅 dry-run）：

```bash
cd npm/abx-cli && npm pack --dry-run
# 用假 dist 目录演练发布脚本：
bash scripts/publish-npm.sh 0.2.0 /path/to/fake-dist --dry-run
# 演练 crates.io 打包（abx-core + abx）：
bash scripts/publish-cargo.sh --dry-run
```

发布流程（`.github/workflows/release.yml`）：打 `vX.Y.Z` tag → 四平台构建 → 上传 GitHub Release 资产 → `scripts/publish-npm.sh` 发布 4 个平台子包与主包 `abx-cli`（npm 认证使用 GitHub Actions OIDC Trusted Publisher，workflow 文件名 `release.yml`，无需 `NPM_TOKEN`；`0.0.1-alpha` 是最初只用于预留包名和引导 Trusted Publisher 的占位版本，平台包尚未包含真实二进制；预发布版本自动使用 `alpha`/`beta`/`rc` 等 dist-tag，不覆盖 `latest`）→ `scripts/publish-cargo.sh` 按依赖顺序发布 `abx-core` 与 `abx` 到 crates.io（配置了 `CARGO_REGISTRY_TOKEN` 时执行）。
