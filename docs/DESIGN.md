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
  agent_browser.rs agent-browser 路径解析与 JSON 输出解析
  cdp.rs           CDP WebSocket 注入（tokio-tungstenite）与 /json/version 解析
  inject.rs        inject --session / --cdp / --all-managed 逻辑与报告
  registry.rs      注册表文件读写（损坏自动备份重建）
  watch.rs         sidecar mtime 轮询 + 增量注入 + watch-state.json
  system.rs        System trait（文件/命令/uid/mtime）与 RealSystem
  templates.rs     config.toml / sink.yaml / source.yaml / plist / systemd 单元模板
  agentcookie.rs   托管 agentcookie 下载（curl + sha256 + codesign）与代理执行
  skill.rs         abx 自身 skill 展示（show）与 abw 改版 agent-browser skill 生成/安装/备份/卸载恢复
  init.rs          abx init（hub/node + 自动 cookie source/sink）与 uninstall 编排
  tunnel/          节点网络（hub/node/connect/enroll/cookie 转发）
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
| `~/.agentcookie/cookies-plain.db`（`ABX_SIDECAR_DB`） | agentcookie sidecar（只读） | — |
| `~/.agentcookie/agentcookie-source.log` | macOS source 日志 | — |
| `~/.local/share/abx/bin/agentcookie-v1.11.0` | 托管 agentcookie 二进制 | 0700 |
| `~/.local/bin/abw` | macOS source 初始化复制的 wrapper | 0755 |
| `~/.config/agentcookie/{sink,source}.yaml` | agentcookie 配置 | — |
| `~/.config/systemd/user/{agentcookie-sink,abx-watch,abx-hub,abx-node}.service` | Linux 常驻服务 | 0644 |
| `~/.local/share/abx/hub-nodes.json` | hub 节点审批注册表（0600） | 0600 |
| `~/Library/LaunchAgents/com.yinhangfeng.{agentcookie-source,abx-sink,abx-watch,abx-hub,abx-node}.plist` | macOS LaunchAgent | 0644 |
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
- `--cdp` / `--remote` / `--node` / `--auto-connect` 或显式 `--state` / `AGENT_BROWSER_STATE` → `external`（不注入）。
- 只有 `kind=managed && cookieSync=true` 的活跃 session 会被 `abx watch` / `abx inject --all-managed` 注入；不活跃条目会被清理。

### 3.3 CDP 注入

`abx-core::cdp` 把 `StateCookie` 映射为 `Storage.setCookies` 参数：`__Host-` 前缀强制 secure/`/`/无 domain；`SameSite=None` 非 Secure 降级 `Lax`；session cookie 不写 `expires`；`http://host:port` 端点先 GET `/json/version` 取 `webSocketDebuggerUrl`。每 500 条分块，每块 15s 超时，单块失败记入 `errors` 不中断后续块。`--json` 报告字段：`injected[]{target,session,cookies,chunks}`、`skipped[]{session,reason}`（`disabled`/`external`/`unregistered`）、`errors[]{target,error}`。

### 3.4 配置

TOML，未知字段忽略；优先级 CLI > 环境变量 > 配置文件 > 默认值。字段：`agent_browser_path`、`state_path`、`sidecar_db`、`watch.interval_ms`（5000）、`remote.port`（9222，Chrome 调试默认端口）、`domain_allowlist`/`domain_blocklist`、`cookie.max`（3000）；`[node]`：`id`、`listen`（默认 `127.0.0.1:7940`）、`advertise`、`hub`、`node_key`、`network_token`（审批后自动写回）、`cookie_sync`（`off`/`source`/`sink`）、`cookie_target`（默认 `hub`）、`allowed_ports`（除 `remote.port` 与 sink 9998 外额外允许转发的端口）。域规则：精确 host、`.example.com` 或 `%.example.com` 后缀匹配，blocklist 优先。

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

- `abx init --as hub|node` 统一安装节点网络服务：Linux 写 `abx-hub.service` / `abx-node.service`，macOS 写对应 LaunchAgent；再按 cookie 同步角色安装 cookie 服务。
- cookie sink（hub 与 Linux node 默认）：Linux 生成 `agentcookie-sink.service`（托管 agentcookie 二进制 `sink`，监听 `127.0.0.1:9998`）与 `abx-watch.service`（`abx watch`）；macOS 生成 `com.yinhangfeng.abx-sink` / `com.yinhangfeng.abx-watch` LaunchAgent。`WorkingDirectory=%h`、`Environment=PATH=<通用默认值>`；执行 `systemctl --user daemon-reload` 与逐单元 `enable --now`，失败降级为警告并打印手工命令。
- cookie source（macOS node 默认）：LaunchAgent `com.yinhangfeng.agentcookie-source`，参数含 `--watch --skip-local-storage`，`RunAtLoad`、`KeepAlive SuccessfulExit=false`、`ThrottleInterval 10`，stdout/stderr 指向 `~/.agentcookie/agentcookie-source.log`；`launchctl bootout/bootstrap` 失败降级警告。待 hub 审批时对 abx 托管的旧 source/sink/watch LaunchAgent 执行 `bootout` + `disable`（跨登录/重启不自动加载，审批后由 `enable` + `bootstrap` 恢复），并区分“未加载”和真实失败告警。`source.yaml` 的 `sink.url` 收敛为 `http://127.0.0.1:9999`（保留其他字段，改动前备份）。
- systemd 单元中的 `PATH` 为通用默认值（`/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:$HOME/.local/bin:$HOME/.cargo/bin`），nvm 等自定义路径需用户调整或设置 `ABX_AGENT_BROWSER`。

### 3.9 cookie 同步经节点网络

- hub 与 Linux node 默认 `cookie_sync = "sink"`：`sink.yaml` 合并/收敛 `listen.addr = 127.0.0.1:9998`、`live_cdp.enabled: false`、`skip_chrome_sqlite: true`，缺 `blocklist.yaml` 时写 `policy: blocklist`；`node.allowed_target_ports()` 自动包含 9998，经节点网络鉴权后可被转发访问，不暴露公网监听。
- macOS node 默认 `cookie_sync = "source"`：`source.yaml` 的 `sink.url` 收敛为 `http://127.0.0.1:9999`（`security.shared_secret` 由 network_token 经域分离 SHA-256 自动派生写入，其他用户字段保留）；`abx node` 常驻进程在本地启动 127.0.0.1:9999 转发器，经节点网络把连接转发到目标节点（`cookie_target`，默认 `hub` 别名表示 hub 自身；可用 `--cookie-target` 指定其他 sink 节点）的 9998 端口。转发器与节点守护进程共享 `network_token` 状态，token 轮换后后续连接自动使用新 token。
- `--cookie-sync source|sink|off` 可覆盖默认；`--cookie-target` 仅在 source 生效。旧的独立 `source`/`sink`/`sink-only`/`runner` 角色、`abx relay`、`abx remote`（反向 SSH 隧道与 setup/uninstall）及手工 `--token`/`ABX_NODE_TOKEN`/`ABX_NODE_KEY` 均已移除。
- shared_secret：由节点网络共享 token 经 `SHA-256("abx-agentcookie-shared-secret-v1\0" || network_token)` 派生 64 位 hex，`merge_source_yaml` / `merge_sink_yaml` 强制写入 `security.shared_secret`（agentcookie v1.11 的 `shared_secret` 兼容路径，>=32 字节）。新节点 init 时尚无 token，先写空值且只写入 cookie 服务单元/plist、停止/禁用可能残留的 abx 托管旧 cookie 服务、不启用/启动（`abx-watch` 可正常启动；非 abx 管理的同名服务跳过并告警）；审批后由 `abx node` 调用 `cookie_sync::refresh_cookie_sync_for_token` 更新 YAML（备份文件名冲突时追加序号，避免同秒覆盖），Linux 上启用并重启 `agentcookie-sink`、macOS 上 `enable` + bootstrap `agentcookie-source`/`abx-sink`；`abx node` / `abx hub` 启动时调用（`spawn_blocking`，失败短暂重试），`abx hub` 运行中每 2 秒检查配置 token 变化并自动刷新，`abx hub revoke` 轮换 token 后也执行同样刷新。`cookie_sync=off` 或切换角色时会清理不再需要的 abx 托管旧服务。 每次运行期刷新结果（时间/成败/是否变更/错误）写入 `~/.cache/abx/cookie-refresh.json`（0600），由 `abx status` / `abx doctor` 的 `cookieRefresh` 展示。

### 3.10 skill

- **abx 自身 skill**：`crates/abx/skills/abx/SKILL.md`（编译时 `include_str!` 进二进制，`skill::EMBEDDED_ABX_SKILL`），遵循 writing-for-agents：frontmatter `name: abx`、description 覆盖安装 abx / hub-node 接入与审批 / cookie 同步 / 远程 Chrome / 诊断触发分支、`allowed-tools: Bash(abx:*), Bash(abw:*), Bash(npm:*), Bash(ssh:*)`；正文含接通机器工作流（安装 → hub → node → 审批 → 验证）、使用链路（登录态复用、远端 Chrome）、诊断与边界，`abw skills get core` / `abx --help` 等环境指针渐进披露长参考，末尾 `<!-- managed by abx -->`。`abx skill show [--json]` 只读输出（`--json` 附 `name/source/content`，`source` 固定 `"embedded"`），不落盘、不安装；`abx` 不提供 skill install/uninstall。
- **abw 改版 agent-browser skill**（最初设计）：`skill::preview_abw_skill` / `skill::install` 优先读取已安装 agent-browser 包的官方 `skills/agent-browser/SKILL.md`（兼容符号链接与 canonicalize 路径；找不到时用 `BUILTIN_STUB`），`transform_skill` 一次性把 `agent-browser` 替换为 `abw`、改写 frontmatter `name` 为 `agent-browser`，并追加 `## abx 扩展` 章节（默认同步与关闭、session 规范、不同步场景、`abx watch`/`inject`、节点网络 `abw --node` / 本机 `abw --remote`、`abx doctor`/`status` 排错、仅 cookie/DBSC 局限）与 `<!-- managed by abx -->` 标记。`abw skill install [--force] [--dry-run]` 写入 `~/.agents/skills/agent-browser/SKILL.md`（已有且未 `--force` 报错，覆盖前备份 `SKILL.md.bak.<ts>`）；`abw skill uninstall [--dry-run]` 恢复最新备份或删除；`abx init` / `abx uninstall` 复用同一逻辑自动安装/恢复。`doctor` / `status` 检查默认 `agent-browser` skill 的托管标记。
- `abw` 的纯信息命令判定同时覆盖 `skills ...` 与 `session id ...`，保证 `abw skills get core` / `abw session id --scope worktree` 不触发 sync 与 `--state` 注入；`abw skill ...` 在 wrapper 入口直接拦截处理，不触发 state 同步。

### 3.11 诊断与状态

- `doctor` 检查项：`config`、`agent-browser`（缺失 fail）、`agentcookie`、`sidecar`、`state`（解析失败 fail）、`registry`、`service`（检查 LaunchAgent 或 systemd user 单元）、`node`（缺 node_key 且无 network_token 时 warn；有 id/token 但缺 `[node].hub` 且未安装 hub 服务时 warn）、`skill`；配置损坏时 `config::load_lenient` 退回默认并报告 fail；单项异常不影响其余检查。
- `status` 输出（camelCase）：`state{path,exists,modifiedAt,count}`、`sidecar{...}`、`registry{path,entries,activeManaged}`、`lastInject{lastInjectAt,sessions,cookies}|null`、`node{id,listen,hub,hasNetworkToken,hasNodeKey,cookieSync,cookieTarget}`、`skill{name,path,installed}`。watcher 在非 dry-run 且实际有注入时写 `watch-state.json`。

### 3.12 节点网络（v0.2，含 2026-12-20 安全/可靠性加固）

- **模型**：每台机器运行同一套 `abx`，一个固定地址节点充当 `hub`（同时也是普通节点）；其余节点运行 `abx node` 主动连接 hub 注册，保持控制长连接（心跳 + 断线指数退避重连）。任意节点都可以作为 `abx connect` / `abw --node` 的发起端。
- **免 token 审批入网（ADR 0011）**：`abx init --as node` 本地生成 32 字节随机 `node_key` 并写入 `[node].node_key`（0600，无环境变量覆盖），新节点初始 `[node].network_token` 为空；node 守护进程先发 `enroll {node_id,node_key,listen_port,advertise}`，hub 把申请写入 `<data_dir>/hub-nodes.json`（0600、进程锁 + 原子写，仅保存密钥 SHA-256 摘要）并保持 `pending`。管理员执行 `abx hub pending` 查看、`abx hub approve <id>` 批准、`abx hub revoke <id>` 吊销、`abx hub nodes` 查看全部；批准后节点下次重试收到 `enroll_ok {token}`，原子写回 `[node].network_token` 并转入正常 `register`。`pending/revoked` 节点注册被拒绝；已建立控制连接每 5 秒复查注册表，吊销在 5 秒内断开；`revoke` 同时轮换 hub 配置中的共享 token，运行中 hub 鉴权读取最新配置，其他已批准节点遇 `token 无效` 时清空旧 token 并用 `node_key` 自动重新入网，被吊销节点被拒绝。相同 `node_id` 不同密钥、同一密钥改绑其他 id 或吊销后换名申请均拒绝；只有 hub 已批准（approved）的登记节点可注册，未登记 id 即使持有共享 token 也被拒绝（不再兼容手工 token 模式）。
- **默认监听与暴露面**：`DEFAULT_NODE_LISTEN = 127.0.0.1:7940`（仅回环）；跨机直连需显式 `--listen 0.0.0.0:7940`。监听非回环地址时启动日志提示「明文 TCP，仅限可信局域网 / WireGuard」。hub、node 直连监听、本地转发器各自最多 256 个并发连接（`Semaphore::try_acquire`，超限丢弃并记日志）；每节点中继任务并发上限 256。握手超时 5s；同一来源 IP 60s 内鉴权失败 10 次封禁 30s（成功鉴权清零）。
- **协议**（`abx-core::node::NodeMessage`，单行 JSON，`type` 字段 snake_case；握手后同一条 TCP 连接进入裸字节流，逐字节读到 `\n`，控制行上限 64KiB）：
  - `enroll` / `enroll_pending` / `enroll_ok` / `enroll_rejected`：节点本地密钥申请加入与 hub 审批结果（见上）。
  - `register` / `register_ok`：节点注册（token、node_id、listen_port、可选 advertise）；hub 先校验共享 token（或轮换后的最新配置 token），再校验节点审批状态（未登记、`pending`、`revoked` 均拒绝），并校验 `node_id` 格式、`listen_port != 0`、`advertise` 为合法 `host:port`；记录直连地址（advertise，否则来源 IP + listen_port）。同 node_id 新连接顶替旧连接（记录日志）。
  - `lookup` / `lookup_ok`：查询目标节点在线状态与直连地址；目标 id `hub` 作为别名指向 hub 自身（cookie 默认目标），查询 hub 自身时使用 hub 的 `advertise`（缺省无直连地址，走中继）。
  - `connect` / `connect_ok`：直连目标节点的监听端口并指定 `target_port`；校验 token 与目标端口白名单后，2s 超时内连接目标本地 `127.0.0.1:target_port`，随后裸字节转发。
  - `relay_open` / `relay_open_ok`：直连不可达或无直连地址时向 hub 申请中继；目标 `hub` 别名映射为 hub 自身，目标为 hub 自身时 hub 校验自身白名单并直接连接本机 `target_port`。hub 生成 16 字节随机 `stream_id`（时间戳 + 序号 + 进程/栈地址熵的 SHA-256 前 16 字节 hex）。
  - `relay_request`（hub → 目标节点控制连接）/ `relay_join {token, stream_id, node_id}` / `relay_join_ok`：目标节点收到 `relay_request` 后校验白名单与本地端口，再回连 hub 发送 `RelayJoin`；hub 要求 `node_id` 必须等于该 `stream_id` 记录的 `target_node`（不匹配时拒绝且不消耗待配对项），配对成功后在 hub 上双向复制两条 TCP 流。
  - `relay_failed {stream_id, message}`（目标节点 → hub 控制连接）：目标节点端口不在白名单、本地端口不可达、回连/加入失败时立即回传，hub 立即把错误发给发起方（不再等满 15s 中继超时）；`pending_relays` 在失败、取消、超时、节点离线分支统一清理。
  - `ping` / `pong`：控制连接双向心跳，每 10s 发送一次；35s 未收到任何消息即断开（node 断开后按 2s→4s→…→30s 指数退避 + 0–500ms 抖动重连，连接稳定 ≥10s 重置退避）。hub 正常退出/优雅关闭时通知已注册节点断开。
  - `error`：token 错误、节点不在线、目标端口不在允许转发列表、advertise 非法等。`token` 比较为常量时间（SHA-256 + 逐字节异或累计）；协议解析错误不回显原始行，避免 token 进入日志；空 token 在 hub/node 入口直接拒绝。
- **端口白名单**：`[node].allowed_ports` 为额外允许端口；有效白名单 = `[remote.port]`（0 时回退 9222）∪ `allowed_ports` ∪（当 `cookie_sync = "sink"` 时的 9998）（去重排序）。默认只允许 `remote.port`（9222）及 sink 节点的 9998；端口 0 永远拒绝。目标节点在 `Connect` / `RelayRequest` 时校验自身白名单，hub 作为目标时在 `Connect` / `RelayOpen` 校验自身白名单。
- **连接选择**：`open_tunnel` 先向 hub `lookup`；有直连地址时尝试直连（总超时 900ms），失败或没有直连地址才走 hub 中继；每步日志输出到 stderr。`--once` 模式下转发中断会返回错误（非 0 退出）。
- **数据通道语义**：不设空闲超时（CDP/WebSocket 会话可能长时间静默）；半关闭由 `copy_bidirectional` 保证，转发错误会记录日志（客户端 `--once` 会向上传播）。
- **`abx connect`**：默认监听 `127.0.0.1:0`（系统分配端口并打印实际地址；`--local` 可指定），每个本地连接建立一条到目标节点 `target_port` 的隧道并双向复制；`--once` 处理一个连接后退出。hub/token 缺省取 `[node].hub` / `[node].network_token`；空 `--node` 或 `--remote 0` 退出码 2。
- **`abw --node <id[:port]>`**：在后台线程启动仅监听 `127.0.0.1:0` 的临时转发器（3s 启动超时；启动超时丢弃接收端时线程不会进入常驻循环），把参数改写为 `--remote <本地端口>`（external 模式，不注入 cookie state），随后按 `--remote` 规则展开 `--cdp <本地端口> --pin-tab`。使用前要求配置 `[node].hub` 与非空 `[node].network_token`；`--node` 与 `--remote` / `--cdp` / `--auto-connect` / `--pin-tab` 互斥（退出码 2）。`NodeSpec` 仅接受 `[A-Za-z0-9._-]+` 的非 `-` 开头 id 与非 0 端口，`mac-1:abc`、`a:b:1`、`mac-1:`、`-h`、`--node=-h` 均拒绝（退出码 2）。
- **`abx init --as hub|node`**：把 `--id/--listen/--advertise/--hub/--cookie-sync/--cookie-target` 语义合并进 `config.toml` 的 `[node]` 节（保留 `allowed_ports` 与其他段/注释；旧版无 `# managed by abx` 标记的配置会补上标记，确保 `uninstall` 清理 `[node]` 字段；`--as hub` 清空旧的上游 `hub` 与 `node_key`）。缺省值：id 取配置或净化后的主机名；hub 首次且网络 token 为空时用 CSPRNG 生成 32 字节随机 token（只保存在 0600 配置，不打印），已有 token 保留；node 首次自动生成 32 字节随机 `node_key`（已有保留），不要求 `--token`；hub 默认监听 `0.0.0.0:7940`，node 默认 `127.0.0.1:7940`；`--advertise` 缺省由 hub 使用来源 IP + 监听端口推断。cookie 同步角色默认 hub / Linux = `sink`、macOS node = `source`，可用 `--cookie-sync` 覆盖；写入节点常驻服务（macOS LaunchAgent / Linux systemd）与 cookie 服务，并安装 `abw` 与 skill。
- **卸载**：`abx uninstall` 清理 `abx-hub` / `abx-node`、`agentcookie-sink` / `abx-watch` 服务单元/plist、带标记的 `sink.yaml` / `source.yaml` / plist 以及补过标记的旧配置。
- **诊断与状态**：`abx doctor` 的 `node` 项把 `[node].network_token` 或 `[node].node_key` 任一配置视为有效凭据，并在「有凭据、缺 hub、且未安装 hub 服务」时给出 warn；`abx status` 的 `node` 字段输出 id/listen/hub、`hasNetworkToken`、`hasNodeKey`、`cookieSync`、`cookieTarget`（不输出密钥/token 明文）。
- **模块结构**：`crates/abx/src/tunnel/{mod.rs,hub.rs,node.rs,client.rs,enroll.rs,tests.rs}`，共享编解码/鉴权/限速/心跳常量/`connect_local`/`bridge_or_log` 在 `mod.rs`，hub 注册与中继在 `hub.rs`，node 监听与控制连接维护在 `node.rs`，客户端与本地转发器/`abw` 转发线程在 `client.rs`。
- **限制/后续**：当前协议为单 hub、无 TLS（依赖局域网 / WireGuard 等可信网络）；`node_key` 在 `Enroll` 中随明文协议传输、未做独立挑战签名，数据面仍使用审批后下发的共享网络 token（吊销时轮换），未按节点做细粒度 ACL；多 endpoint/profile/domain ACL、push 事件触发注入、本地 agent-browser 同步仍在后续计划中。

## 4. 与 PRD 草案的差异 / 已定决策

| 主题 | PRD 草案 | 已实现 |
| --- | --- | --- |
| 配置格式 | TOML 或 JSON | TOML（`~/.config/abx/config.toml`） |
| 分发 | GitHub Releases / npm 等 | npm `abx-cli` + 平台子包（`scripts/publish-npm.sh`）；GitHub Release 附 `abx-<tag>-<platform>.tar.gz` 与 sha256 |
| `abx init` | `abx init [--as <role>] [--dry-run]` | `--as hub\|node`，按平台自动配置 cookie source/sink，支持 `--cookie-sync` / `--cookie-target` |
| agentcookie 下载 | 需要核实 release asset | 固定 `v1.11.0`，`checksums.txt` + sha256 + macOS codesign；支持 mirror/asset/本地路径覆盖 |
| 远端初始化 | `abx remote setup` | 已移除；各机器独立 `abx init --as node --hub <hub>` + hub 审批 |
| skill 来源 | 官方包或内置 | `abx skill show` 内置自身 skill（`crates/abx/skills/abx/SKILL.md`）；`abw skill install`/`abx init` 读取官方 agent-browser stub 生成改版并覆盖安装 |
| watcher 注入 | 全量或增量待定 | sidecar 变化时对活跃 managed session 全量 `Storage.setCookies`（分块 500） |
| 配对 | 已定 | 由节点网络 token 自动派生 `security.shared_secret` 并写入 source/sink，审批与 token 轮换后自动刷新并重启 cookie 服务 |
| 配置加载 | — | `abx doctor` 使用宽松加载，配置损坏不崩溃 |

## 5. 端到端验证清单（真实环境待复核）

本机（WSL2/CI 无真实 Mac/Chrome）无法执行真实下载与跨机链路，已完成 mock/离线测试与发布脚本演练。在有网真机环境按以下步骤验收：

1. 发布/安装：`npm install -g abx-cli` 或使用 release 产物；`abx --version`、`abw --version`。
2. 初始化节点网络：固定地址机器 `abx init --as hub`（默认监听 `0.0.0.0:7940`，自动生成内部 token）；Mac/Linux 机器 `abx init --as node --hub <hub-host>:7940`；hub 上 `abx hub pending` / `abx hub approve <id>` 后 `abx hub nodes` 显示 approved，节点自动上线。
3. cookie 同步：Linux hub/node 上 `systemctl --user status agentcookie-sink abx-watch abx-node`（或 hub）均为 active，`sink.yaml` 监听 `127.0.0.1:9998` 且没有对公网开放 9999；Mac 上 `launchctl print gui/$(id -u)/com.yinhangfeng.agentcookie-source` 与 `com.yinhangfeng.abx-node` 为运行态，`source.yaml` 的 `sink.url` 为 `http://127.0.0.1:9999`，审批后两侧 `security.shared_secret` 自动派生且一致；Chrome 登录后 `~/.agentcookie/agentcookie-source.log` 与 sink 侧 `sidecar` 行数增长。
4. 同步与注入：sink 节点 `abx sync` 生成 `state.json`；`abw --session test open https://example.com` 后页面已登录；更新 Mac Chrome 登录态，`abx watch` 注入活跃 session；`abx status` 的 `lastInject` 更新；`abx inject --all-managed --dry-run` 仅列出 managed session。
5. 隔离：`abw --no-cookie-sync --session test-public open ...` 与 `abw --remote` / `abw --node` 不出现在注入列表。
6. 远程 Chrome：目标机器开启 `chrome://inspect/#remote-debugging` 的 Allow remote debugging；任意节点执行 `abw --node <target> open https://example.com` 可用；`abx connect --node <target> --once` 可验证隧道；节点离线/恢复后自动重连。
7. skill：`abx skill show` 输出 `name: abx` 的自身 skill 且不落盘；`abw skill install` 写入 `~/.agents/skills/agent-browser/SKILL.md`（含 `Bash(abw:*)`、`## abx 扩展`、`<!-- managed by abx -->`），`abw skill uninstall` 恢复备份；`abx init` 自动安装并备份旧 skill。
8. 卸载：`abx uninstall` 仅移除带 managed 标记的单元/plist/配置，保留用户自写配置与数据目录；`abx agentcookie version` 仍可用（未删数据目录）。

## 6. 已知限制

- `abx agentcookie` 仅下载/透传 agentcookie；abx 通过自动派生 `security.shared_secret` 完成 source/sink 认证，不依赖用户手工配对。
- 只同步 cookie，不同步 localStorage / IndexedDB；DBSC 站点（如 Google）可能无效。
- CDP 注入只新增/覆盖 cookie，不删除浏览器中已存在但 state 中不存在的 cookie。
- 未支持 `wss://` CDP 端点（本地调试端点为 `ws://` / `http://`）。
- systemd 单元 PATH 为通用默认值，nvm 等自定义环境需手工调整。
