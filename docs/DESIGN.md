# abx 设计说明与已实现契约（v0.1 + v0.2 节点网络）

本文档记录 M0–M6 实现完成后的架构、关键契约与与 PRD 草案的差异；产品目标见 [PRD.md](PRD.md)，每个里程碑的实施决策见 [adr/](adr/)。

## 1. 代码结构

```
crates/abx-core/   纯逻辑（无 IO / 无网络 / 无进程）
  config.rs        配置模型、TOML 解析、环境变量覆盖、域过滤规则
  paths.rs         默认路径解析（支持环境变量覆盖）
  net.rs           host:port 解析（裸端口、IPv6）
  state.rs         storageState 数据结构与 sidecar 行 → cookie 映射
  registry.rs      session 注册表模型
  cdp.rs           storageState cookie → CDP Storage.setCookies 参数映射
  wrapper.rs       abw 参数解析、启动计划与归类

crates/abx/        可执行 crate（IO / 进程 / 网络 / 服务）
  config.rs        LoadedConfig 合并加载、load_lenient
  sync.rs          sidecar（SQLite 只读）→ storageState 原子写入
  relay.rs         TCP 转发（SIGINT/SIGTERM 优雅退出）
  agent_browser.rs agent-browser 路径解析与 JSON 输出解析
  cdp.rs           CDP WebSocket 注入（tokio-tungstenite）与 /json/version 解析
  inject.rs        inject --session / --cdp / --all-managed 逻辑与报告
  registry.rs      注册表文件读写（损坏自动备份重建）
  watch.rs         sidecar mtime 轮询 + 增量注入 + watch-state.json
  system.rs        System trait（文件/命令/uid/mtime）与 RealSystem
  templates.rs     config.toml / sink.yaml / source.yaml / plist / systemd 单元模板
  agentcookie.rs   托管 agentcookie 下载（curl + sha256 + codesign）与代理执行
  skill.rs         agent-browser skill 改版、安装（备份）与卸载（恢复）
  init.rs          abx init（source/sink/sink-only/runner）与 uninstall 编排
  remote.rs        反向 ssh 隧道（up/status/down）与远端 setup/uninstall
  doctor.rs        环境诊断检查项
  status.rs        状态摘要与 watch 状态文件
  bin/abx.rs       主命令入口与输出
  bin/abw.rs       agent-browser wrapper 入口
```

## 2. 路径与权限

| 路径 | 说明 | 权限 |
| --- | --- | --- |
| `~/.config/abx/config.toml`（`ABX_CONFIG`） | 主配置 | 0600 |
| `~/.cache/abx/state.json`（`ABX_STATE_PATH`） | Playwright storageState | 0600，目录 0700 |
| `~/.cache/abx/sessions.json` | session 注册表 | 0600 |
| `~/.cache/abx/watch-state.json` | 最近一次 watch 注入摘要 | 0600 |
| `~/.cache/abx/remote-<port>.pid` / `.log` | 反向隧道 pid / 日志 | 0600 |
| `~/.agentcookie/cookies-plain.db`（`ABX_SIDECAR_DB`） | agentcookie sidecar（只读） | — |
| `~/.agentcookie/agentcookie-source.log` | macOS source 日志 | — |
| `~/.local/share/abx/bin/agentcookie-v1.11.0` | 托管 agentcookie 二进制 | 0700 |
| `~/.local/bin/abw` | macOS source 初始化复制的 wrapper | 0755 |
| `~/.config/agentcookie/{sink,source}.yaml` | agentcookie 配置 | — |
| `~/.config/systemd/user/{agentcookie-sink,abx-relay,abx-watch}.service` | Linux 常驻服务 | 0644 |
| `~/Library/LaunchAgents/com.yinhangfeng.agentcookie-source.plist` | macOS source LaunchAgent | 0644 |
| `~/.agents/skills/<name>/SKILL.md` | 改版 skill | 0644 |

## 3. 关键契约

### 3.1 storageState（`state.json`）

Playwright `storageState` 兼容 JSON：`{ "cookies": [...], "origins": [] }`。sidecar 读取用 `rusqlite`（bundled）只读打开，`expires_utc` / `last_access_utc` 以文本读出后用 `i128` 换算 Chrome epoch（1601-01-01）。过期、sealed、超 `cookie.max`、被域过滤规则排除的条目会被过滤并在 `SyncOutcome.stats` 统计；`state mtime >= sidecar mtime` 时跳过重建（`--force` 强制）。写入走同目录临时文件 + `fsync` + rename。

### 3.2 注册表（`sessions.json`）

```json
{ "version": 1, "sessions": { "<name>": { "cookieSync": true, "kind": "managed"|"external", "updatedAt": 1700000000 } } }
```

- `abw` 默认启动 → `managed` + `cookieSync=true`；
- `abw --no-cookie-sync` / `ABX_NO_COOKIE_SYNC=1` → `disabled`（`managed` + `cookieSync=false`）；
- `--cdp` / `--remote` / `--auto-connect` 或显式 `--state` / `AGENT_BROWSER_STATE` → `external`（不注入）。
- 只有 `kind=managed && cookieSync=true` 的活跃 session 会被 `abx watch` / `abx inject --all-managed` 注入；不活跃条目会被清理。

### 3.3 CDP 注入

`abx-core::cdp` 把 `StateCookie` 映射为 `Storage.setCookies` 参数：`__Host-` 前缀强制 secure/`/`/无 domain；`SameSite=None` 非 Secure 降级 `Lax`；session cookie 不写 `expires`；`http://host:port` 端点先 GET `/json/version` 取 `webSocketDebuggerUrl`。每 500 条分块，每块 15s 超时，单块失败记入 `errors` 不中断后续块。`--json` 报告字段：`injected[]{target,session,cookies,chunks}`、`skipped[]{session,reason}`（`disabled`/`external`/`unregistered`）、`errors[]{target,error}`。

### 3.4 配置

TOML，未知字段忽略；优先级 CLI > 环境变量 > 配置文件 > 默认值。字段：`agent_browser_path`、`state_path`、`sidecar_db`、`watch.interval_ms`（5000）、`relay.listen`/`target`（`127.0.0.1:9999` → `127.0.0.1:9998`）、`remote.host`/`port`（9222）、`domain_allowlist`/`domain_blocklist`、`cookie.max`（3000）。域规则：精确 host、`.example.com` 或 `%.example.com` 后缀匹配，blocklist 优先。

### 3.5 CLI 输出与退出码

- 支持 `--json` 的命令统一 envelope：成功 `{"ok":true,"data":...}`；失败 `{"ok":false,"error":"..."}` 且退出码 1（参数用法错误退出码 2）。
- `doctor --json` 的 `ok` 表示不存在 `fail` 检查项，存在时退出码 1。
- `abx agentcookie` 透传参数与退出码（信号 128+n），找不到二进制退出 127。
- `abw` 继承 agent-browser 的 stdio 与退出码，agent-browser 缺失退出 127。

### 3.6 生成文件与卸载

abx 生成的文件带 `# managed by abx`（plist 用 `<!-- managed by abx -->`）。`abx uninstall` 只删除带标记的文件并停用对应服务；非托管文件/用户自有配置保留并提示；skill 有 `SKILL.md.bak.*` 备份时恢复最新一份，否则删除；数据目录（含托管 agentcookie 二进制）保留。

### 3.7 agentcookie 托管下载

默认版本 `v1.11.0`，URL 基址 `https://github.com/mvanhorn/agentcookie/releases/download/<tag>/<asset>`，官方 asset 为压缩包 `agentcookie_1.11.0_{linux_amd64|linux_arm64|darwin_universal}.tar.gz`，校验 `checksums.txt`（支持 `hash  file`、`hash *file`、BSD 格式）。用系统 `curl` 下载（不引入 HTTPS 客户端依赖）；目标已存在则跳过；写临时文件→校验压缩包 sha256→用系统 `tar -xzf` 解压并取 `agentcookie` 二进制→chmod 0700→可选 codesign→rename；失败清理临时文件与解压目录。覆盖项：`ABX_AGENTCOOKIE`（已有二进制路径）、`ABX_AGENTCOOKIE_MIRROR`（镜像目录，拼 `<mirror>/<asset>`）、`ABX_AGENTCOOKIE_ASSET`（覆盖 asset 文件名）。

### 3.8 常驻服务

- Linux（`sink`）：`agentcookie-sink.service`（托管 agentcookie 二进制 `sink`）、`abx-relay.service`（`abx relay --listen <relay.listen> --target <relay.target>`）、`abx-watch.service`（`abx watch`），`WorkingDirectory=%h`、`Environment=PATH=<通用默认值>`；执行 `systemctl --user daemon-reload` 与逐单元 `enable --now`，失败降级为警告并打印手工命令。
- macOS（`source`）：LaunchAgent `com.yinhangfeng.agentcookie-source`，参数含 `--skip-local-storage`，`RunAtLoad`、`KeepAlive SuccessfulExit=false`、`ThrottleInterval 10`，stdout/stderr 指向 `~/.agentcookie/agentcookie-source.log`；`launchctl bootout/bootstrap` 失败降级警告。
- systemd 单元中的 `PATH` 为通用默认值（`/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:$HOME/.local/bin:$HOME/.cargo/bin`），nvm 等自定义路径需用户调整或设置 `ABX_AGENT_BROWSER`。

### 3.9 remote 隧道与远端初始化

- `up`：pid 存活直接返回；本机 `127.0.0.1:<port>` TCP 1.5s 探测失败即报错并提示 `chrome://inspect/#remote-debugging`，不启动 ssh。看护脚本 `while true; do ssh -o BatchMode=yes -o ExitOnForwardFailure=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -N -R 127.0.0.1:<port>:127.0.0.1:<port> <host>; sleep 3; done`，通过 `setsid sh -c` 脱离终端成为独立进程组。
- `status --json` 输出 `{pid,running,host,port,logPath,pidPath}`；`down` 对进程组发 SIGTERM（2 秒内未退出补 SIGKILL）并删 pid 文件。
- `setup <ssh-host>`：先 ssh 检查 `node --version && npm --version`（要求主版本 >= 22，否则报错不继续），再 `npm install -g abx-cli && abx init --as sink`；`--dry-run` 只打印命令。`uninstall <ssh-host>` 远端执行 `abx uninstall`。

### 3.10 skill

`abx skill install` 优先读取已安装 agent-browser 包中的 `skills/agent-browser/SKILL.md`，否则用内置 stub；一次性把 `agent-browser` 替换为 `abw`，frontmatter `name` 改为 skill 名，追加中文「## abx 扩展」章节（默认同步与关闭、`session id --scope worktree` 规范、不应同步的场景、watch/inject、remote up/`abw --remote`、doctor/status 排错、仅 cookie/DBSC/localStorage 局限）。`--force` 覆盖前备份，`--dry-run` 不落盘；`uninstall` 恢复最新备份或删除。

### 3.11 诊断与状态

- `doctor` 检查项：`config`、`agent-browser`（缺失 fail）、`agentcookie`、`sidecar`、`state`（解析失败 fail）、`registry`、`service`、`port`（Linux 初始化后）、`node`（有 id 与 token 但缺 `[node].hub` 且未安装 hub 服务时 warn）、`remote`、`skill`；配置损坏时 `config::load_lenient` 退回默认并报告 fail；单项异常不影响其余检查。
- `status` 输出（camelCase）：`state{path,exists,modifiedAt,count}`、`sidecar{...}`、`registry{path,entries,activeManaged}`、`lastInject{lastInjectAt,sessions,cookies}|null`、`node{id,listen,hub,hasToken,hasNodeKey}`、`remote{pid,running,host,port,logPath,pidPath}`、`skill{name,path,installed}`。watcher 在非 dry-run 且实际有注入时写 `watch-state.json`。

### 3.12 节点网络（v0.2，含 2026-12-20 安全/可靠性加固）

- **模型**：每台机器运行同一套 `abx`，一个固定地址节点充当 `hub`（同时也是普通节点）；其余节点运行 `abx node` 主动连接 hub 注册，保持控制长连接（心跳 + 断线指数退避重连）。任意节点都可以作为 `abx connect` / `abw --node` 的发起端。
- **免 token 审批入网（ADR 0011）**：`abx init --as node` 本地生成 32 字节随机 `node_key` 并写入 `[node].node_key`（0600；`ABX_NODE_KEY` 可覆盖），新节点初始 `[node].token` 为空；node 守护进程先发 `enroll {node_id,node_key,listen_port,advertise}`，hub 把申请写入 `<data_dir>/hub-nodes.json`（0600、进程锁 + 原子写，仅保存密钥 SHA-256 摘要）并保持 `pending`。管理员执行 `abx hub pending` 查看、`abx hub approve <id>` 批准、`abx hub revoke <id>` 吊销、`abx hub nodes` 查看全部；批准后节点下次重试收到 `enroll_ok {token}`，原子写回 `[node].token` 并转入正常 `register`。`pending/revoked` 节点注册被拒绝；已建立控制连接每 5 秒复查注册表，吊销在 5 秒内断开；`revoke` 同时轮换 hub 配置中的共享 token，运行中 hub 鉴权读取最新配置，其他已批准节点遇 `token 无效` 时清空旧 token 并用 `node_key` 自动重新入网，被吊销节点被拒绝。相同 `node_id` 不同密钥、同一密钥改绑其他 id 或吊销后换名申请均拒绝；手工 `--token` 旧配置继续兼容（未登记 id 仍可用共享 token 注册）。
- **默认监听与暴露面**：`DEFAULT_NODE_LISTEN = 127.0.0.1:7940`（仅回环）；跨机直连需显式 `--listen 0.0.0.0:7940`。监听非回环地址时启动日志提示「明文 TCP，仅限可信局域网 / WireGuard」。hub、node 直连监听、本地转发器各自最多 256 个并发连接（`Semaphore::try_acquire`，超限丢弃并记日志）；每节点中继任务并发上限 256。握手超时 5s；同一来源 IP 60s 内鉴权失败 10 次封禁 30s（成功鉴权清零）。
- **协议**（`abx-core::node::NodeMessage`，单行 JSON，`type` 字段 snake_case；握手后同一条 TCP 连接进入裸字节流，逐字节读到 `\n`，控制行上限 64KiB）：
  - `enroll` / `enroll_pending` / `enroll_ok` / `enroll_rejected`：节点本地密钥申请加入与 hub 审批结果（见上）。
  - `register` / `register_ok`：节点注册（token、node_id、listen_port、可选 advertise）；hub 先校验共享 token（或轮换后的最新配置 token），再校验节点审批状态（登记为 `pending`/`revoked` 拒绝；未登记兼容旧 token 模式），并校验 `node_id` 格式、`listen_port != 0`、`advertise` 为合法 `host:port`；记录直连地址（advertise，否则来源 IP + listen_port）。同 node_id 新连接顶替旧连接（记录日志）。
  - `lookup` / `lookup_ok`：查询目标节点在线状态与直连地址；查询 hub 自身时使用 hub 的 `advertise`（缺省无直连地址，走中继）。
  - `connect` / `connect_ok`：直连目标节点的监听端口并指定 `target_port`；校验 token 与目标端口白名单后，2s 超时内连接目标本地 `127.0.0.1:target_port`，随后裸字节转发。
  - `relay_open` / `relay_open_ok`：直连不可达或无直连地址时向 hub 申请中继；目标为 hub 自身时 hub 校验自身白名单并直接连接本机 `target_port`。hub 生成 16 字节随机 `stream_id`（时间戳 + 序号 + 进程/栈地址熵的 SHA-256 前 16 字节 hex）。
  - `relay_request`（hub → 目标节点控制连接）/ `relay_join {token, stream_id, node_id}` / `relay_join_ok`：目标节点收到 `relay_request` 后校验白名单与本地端口，再回连 hub 发送 `RelayJoin`；hub 要求 `node_id` 必须等于该 `stream_id` 记录的 `target_node`（不匹配时拒绝且不消耗待配对项），配对成功后在 hub 上双向复制两条 TCP 流。
  - `relay_failed {stream_id, message}`（目标节点 → hub 控制连接）：目标节点端口不在白名单、本地端口不可达、回连/加入失败时立即回传，hub 立即把错误发给发起方（不再等满 15s 中继超时）；`pending_relays` 在失败、取消、超时、节点离线分支统一清理。
  - `ping` / `pong`：控制连接双向心跳，每 10s 发送一次；35s 未收到任何消息即断开（node 断开后按 2s→4s→…→30s 指数退避 + 0–500ms 抖动重连，连接稳定 ≥10s 重置退避）。hub 正常退出/优雅关闭时通知已注册节点断开。
  - `error`：token 错误、节点不在线、目标端口不在允许转发列表、advertise 非法等。`token` 比较为常量时间（SHA-256 + 逐字节异或累计）；协议解析错误不回显原始行，避免 token 进入日志；空 token 在 hub/node 入口直接拒绝。
- **端口白名单**：`[node].allowed_ports` 为额外允许端口；有效白名单 = `[remote.port]`（0 时回退 9222）∪ `allowed_ports`（去重排序）。默认只允许 `remote.port`（9222）；端口 0 永远拒绝。目标节点在 `Connect` / `RelayRequest` 时校验自身白名单，hub 作为目标时在 `Connect` / `RelayOpen` 校验自身白名单。
- **连接选择**：`open_tunnel` 先向 hub `lookup`；有直连地址时尝试直连（总超时 900ms），失败或没有直连地址才走 hub 中继；每步日志输出到 stderr。`--once` 模式下转发中断会返回错误（非 0 退出）。
- **数据通道语义**：不设空闲超时（CDP/WebSocket 会话可能长时间静默）；半关闭由 `copy_bidirectional` 保证，转发错误会记录日志（客户端 `--once` 会向上传播）。
- **`abx connect`**：默认监听 `127.0.0.1:0`（系统分配端口并打印实际地址；`--local` 可指定），每个本地连接建立一条到目标节点 `target_port` 的隧道并双向复制；`--once` 处理一个连接后退出。hub/token 缺省取 `[node].hub` / `[node].token`；空 `--node` 或 `--remote 0` 退出码 2。
- **`abw --node <id[:port]>`**：在后台线程启动仅监听 `127.0.0.1:0` 的临时转发器（3s 启动超时；启动超时丢弃接收端时线程不会进入常驻循环），把参数改写为 `--remote <本地端口>`（external 模式，不注入 cookie state），随后按 `--remote` 规则展开 `--cdp <本地端口> --pin-tab`。使用前要求配置 `[node].hub` 与非空 `[node].token`；`--node` 与 `--remote` / `--cdp` / `--auto-connect` / `--pin-tab` 互斥（退出码 2）。`NodeSpec` 仅接受 `[A-Za-z0-9._-]+` 的非 `-` 开头 id 与非 0 端口，`mac-1:abc`、`a:b:1`、`mac-1:`、`-h`、`--node=-h` 均拒绝（退出码 2）。
- **`abx init --as hub|node`**：把 `--id/--listen/--advertise/--hub/--token/--node_key` 语义合并进 `config.toml` 的 `[node]` 节（保留 `allowed_ports` 与其他段/注释；旧版无 `# managed by abx` 标记的配置会补上标记，确保 `uninstall` 清理 `[node].token`；`--as hub` 清空旧的上游 `hub` 与 `node_key`）。缺省值：id 取配置或净化后的主机名；hub 首次且 token 为空时用 CSPRNG 生成 32 字节随机 token 并打印一次，已有 token 保留；node 首次自动生成 32 字节随机 `node_key`（已有保留），不要求 `--token`；hub 默认监听 `0.0.0.0:7940`，node 默认 `127.0.0.1:7940`；`--advertise` 缺省由 hub 使用来源 IP + 监听端口推断。写入平台常驻服务：
  - macOS：`~/Library/LaunchAgents/com.yinhangfeng.abx-{hub,node}.plist`，写 plist 前创建 `~/.abx` 日志目录（launchd 不自动建父目录）；执行 `abx hub` / `abx node`。
  - Linux：`~/.config/systemd/user/abx-{hub,node}.service`，`systemctl --user enable --now`。
  - 这两个角色不下载 agentcookie，可与 `source`/`sink` 角色叠加执行。
- **卸载**：`abx uninstall` 同样清理 `abx-hub` / `abx-node` 的服务单元/plist，以及补过标记的旧配置。
- **诊断与状态**：`abx doctor` 的 `node` 项把 `[node].token` 或 `[node].node_key` 任一配置视为有效凭据，并在「有凭据、缺 hub、且未安装 hub 服务」时给出 warn；`abx status` 的 `node` 字段输出 id/listen/hub、`hasToken` 与 `hasNodeKey`（不输出密钥/token 明文）。
- **模块结构**：`crates/abx/src/tunnel/{mod.rs,hub.rs,node.rs,client.rs,enroll.rs,tests.rs}`，共享编解码/鉴权/限速/心跳常量/`connect_local`/`bridge_or_log` 在 `mod.rs`，hub 注册与中继在 `hub.rs`，node 监听与控制连接维护在 `node.rs`，客户端与本地转发器/`abw` 转发线程在 `client.rs`。
- **限制/后续**：当前协议为单 hub、无 TLS（依赖局域网 / WireGuard 等可信网络）；`node_key` 在 `Enroll` 中随明文协议传输、未做独立挑战签名，数据面仍使用审批后下发的共享网络 token（吊销时轮换），未按节点做细粒度 ACL；多 endpoint/profile/domain ACL、agentcookie source/sink 统一到节点能力、push 事件触发注入、本地 agent-browser 同步仍在后续计划中。

## 4. 与 PRD 草案的差异 / 已定决策

| 主题 | PRD 草案 | 已实现 |
| --- | --- | --- |
| 配置格式 | TOML 或 JSON | TOML（`~/.config/abx/config.toml`） |
| 分发 | GitHub Releases / npm 等 | npm `abx-cli` + 平台子包（`scripts/publish-npm.sh`）；GitHub Release 附 `abx-<tag>-<platform>.tar.gz` 与 sha256 |
| `abx init` | `abx init [--as <role>] [--dry-run]` | 增加 `--sink-url <URL>`（macOS source 生成 source.yaml 用） |
| agentcookie 下载 | 需要核实 release asset | 固定 `v1.11.0`，`checksums.txt` + sha256 + macOS codesign；支持 mirror/asset/本地路径覆盖 |
| 远端初始化 | `abx remote setup`（下载方式待定） | 远端需 Node.js >= 22 + npm，执行 `npm install -g abx-cli && abx init --as sink` |
| skill 来源 | 官方包或内置 | 优先已安装 agent-browser 包的 skill stub，否则内置 stub |
| watcher 注入 | 全量或增量待定 | sidecar 变化时对活跃 managed session 全量 `Storage.setCookies`（分块 500） |
| 配对 | 待定 | 不代管 `shared_secret`/配对，保留用户已有 `sink.yaml`/`source.yaml` 字段；文档提示由 agentcookie 完成 |
| 配置加载 | — | `abx doctor` 使用宽松加载，配置损坏不崩溃 |

## 5. 端到端验证清单（真实环境待复核）

本机（WSL2，无 `github.com` https 直连、无 n37/Mac 访问）无法执行真实下载与跨机链路，已完成 mock/离线测试、npm `pack --dry-run`、`scripts/publish-npm.sh --dry-run`（假 dist）。在有网真机环境按以下步骤验收：

1. 发布/安装：`npm install -g abx-cli` 或使用 release 产物；`abx --version`、`abw --version`。
2. 下载 agentcookie：在 Mac 与 n37 运行 `abx init`，确认 `~/.local/share/abx/bin/agentcookie-v1.11.0` 从官方 `.tar.gz` 包下载解压并通过 sha256（macOS 另 `codesign --verify --deep --strict`）。
3. Mac source：`abx init --as source --sink-url http://<n37-可达地址>:9999`，`launchctl print gui/$(id -u)/com.yinhangfeng.agentcookie-source` 为运行态；Chrome 登录后 `~/.agentcookie/agentcookie-source.log` 有同步日志。
4. n37 sink：`abx init --as sink`（或从 Mac `abx remote setup n37`）；`systemctl --user status agentcookie-sink abx-relay abx-watch` 均 active；`ss -ltnp | grep 9999` 有监听；`abx doctor` 各项为 ok（`port` 可连、`sidecar` 行数增长）。
5. 同步与注入：n37 上 `abx sync` 生成 `state.json`；`abw --session test open https://example.com` 后页面已登录；更新 Mac Chrome 登录态，`abx watch` 日志出现注入；`abx status` 的 `lastInject` 更新；`abx inject --all-managed --dry-run` 仅列出 managed session。
6. 隔离：`abw --no-cookie-sync --session test-public open ...` 与 `abw --remote ...` 不出现在注入列表。
7. remote：Mac 开启 `chrome://inspect/#remote-debugging` 的 Allow remote debugging；`abx remote up --host n37`、`abx remote status --json` 为 running；n37 上 `abw --remote open https://example.com` 可用；`abx remote down` 后 ssh 进程组退出且 pid 文件删除；断网/断开后看护循环 3 秒重连。
8. skill：`abx skill install` 后 `~/.agents/skills/agent-browser/SKILL.md` 含 `abw` 与「abx 扩展」；`abx skill uninstall` 恢复安装前备份。
9. 卸载：`abx uninstall` 仅移除带 managed 标记的单元/plist/配置，保留用户自写配置与数据目录；`abx agentcookie version` 仍可用（未删数据目录）。

## 6. 已知限制

- `abx agentcookie` 仅下载/透传 agentcookie，不负责其配对与密钥交换（由用户按 agentcookie 文档完成）。
- 只同步 cookie，不同步 localStorage / IndexedDB；DBSC 站点（如 Google）可能无效。
- CDP 注入只新增/覆盖 cookie，不删除浏览器中已存在但 state 中不存在的 cookie。
- 未支持 `wss://` CDP 端点（本地调试端点为 `ws://` / `http://`）。
- systemd 单元 PATH 为通用默认值，nvm 等自定义环境需手工调整。
- `remote down` 通过外部 `kill` 命令发送信号（不引入 libc/unsafe）。