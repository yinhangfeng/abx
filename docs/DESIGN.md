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
  cookie_sync.rs   abx 原生 cookie 同步：内置 Chrome Cookie 读取器导出、加密信封、sink 服务、多 source sidecar/默认 source
  cookie_watch.rs  source 事件 watcher（notify + debounce + 30s baseline + 每目标退避 + 补拉强制推送）
  cookie_pull.rs   sink 主动补拉：hub 能力探测、CookieRefresh 控制面、meta.generatedAt
  agent_browser.rs agent-browser 路径解析与 JSON 输出解析
  cdp.rs           CDP WebSocket 注入（tokio-tungstenite）与 /json/version 解析
  inject.rs        inject --session / --cdp / --all-managed 逻辑与报告
  registry.rs      注册表文件读写（损坏自动备份重建）
  watch.rs         sidecar mtime 轮询 + 增量注入 + watch-state.json
  system.rs        System trait（文件/命令/uid/mtime）与 RealSystem
  templates.rs     config.toml / watch plist 与 systemd 单元模板（含历史托管项清理用的常量）
  chrome_cookie/   原生 macOS/Linux Chrome Cookie 读取与钥匙串/keyring 授权（db / crypto / dbsc / keychain / linux_keyring）
  skill.rs         abx 自身 skill 展示（show）与 abw 改版 agent-browser skill 生成/安装/备份/卸载恢复
  init.rs          abx init（hub/node + 自动 cookie source/sink）与 uninstall 编排
  tunnel/          节点网络（hub/node/connect/enroll/中继）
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
| `~/.cache/abx/cookie-source-state.json` | source 本机 Cookie 导出状态（`ok` / `needs_authorization` / `error`，供 worker 暂停与 status/doctor 展示；不含 Cookie 值） | 0600 |
| `~/.agentcookie/sources/<source_id>/cookies-plain.db` | sink 上每个 source 的 sidecar（只读打开） | 0600（目录 0700） |
| `~/.agentcookie/sources/default` | sink 默认 source id（首个成功推送的 source，原子写入不再改变） | 0600 |
| `~/.agentcookie/cookies-plain.db`（`ABX_SIDECAR_DB`） | 旧版单 sidecar（仅当 sink 尚无默认 source 时作为默认 source 回退；`ABX_SIDECAR_DB` 可覆盖默认 source 的 sidecar 路径） | — |
| `~/.cache/abx/states/<source_id>.json` | 显式节点选择器（`--state node:<uid>`、`--profile node:<uid>`）与非默认 source 的 storageState | 0600，目录 0700 |
| `~/.local/share/abx/profiles/node/<source_id>`（`ABX_DATA_DIR`） | `abw --profile node:<uid>` 的托管持久 Chrome profile | 0700，拒绝符号链接/非目录 |
| `~/.config/systemd/user/{abx-watch,abx-hub,abx-node}.service` | Linux 常驻服务 | 0644 |
| `~/.local/share/abx/hub-nodes.json` | hub 节点审批注册表（0600） | 0600 |
| `~/Library/LaunchAgents/com.yinhangfeng.{abx-watch,abx-hub,abx-node}.plist` | macOS LaunchAgent | 0644 |
| `~/.agents/skills/<name>/SKILL.md` | 改版 skill | 0644 |

## 3. 关键契约

### 3.1 storageState（`state.json`）

Playwright `storageState` 兼容 JSON：`{ "cookies": [...], "origins": [] }`。sidecar 读取用 `rusqlite`（bundled）只读打开，`expires_utc` / `last_access_utc` 以文本读出后用 `i128` 换算 Chrome epoch（1601-01-01）。过期、sealed、超 `cookie.max`、被域过滤规则排除的条目会被过滤并在 `SyncOutcome.stats` 统计；`state mtime >= sidecar mtime` 时跳过重建（`--force` 强制）。写入走同目录临时文件 + `fsync` + rename（0600、目录 0700）。

`abw` 不再读取本机 Chrome 生成 storageState，也不再创建 `~/.cache/abx/states/@local.json`；同机 Chrome 登录态由 agent-browser 原生 `--profile`（复制 profile 为临时只读快照，支持独立 session）或 `--cdp`/`--auto-connect` 处理。source 节点的内置 Chrome Cookie 读取器导出只服务于后台跨节点推送（`ExportedCookie → exported_cookie_row → write_source_sidecar` 写 sidecar）；sink 的 `abx sync` 从 sidecar 读取行并走 `build_state → build_and_write_state`，保留 host-only/domain、Secure、HttpOnly、SameSite、过期时间。`--state node:<uid>` 刷新后替换为原生 `--state <cache>/states/<uid>.json`；`--profile node:<uid>` 以该 state 在启动前静默执行 `agent-browser --profile <dir> ... state load <state.json>` bootstrap（保留命令前后出现的全局 launch flags，stdout 不污染用户输出），运行中由 watcher 通过 CDP 按键合并更新，远端同名 Cookie 覆盖本地、本地独有 Cookie 与非 Cookie 数据保留。state 刷新失败默认告警并继续启动（state 模式剥离 `--state`，profile 模式跳过 bootstrap），`--strict-cookie-sync` 退出 1；错误/日志不包含 Cookie 值。state 作为缓存保留在 `~/.cache/abx`（供运行中的 session/watcher 使用，不随浏览器退出删除；`abx uninstall` 保留数据与缓存），下一次 sync 覆盖；托管 profile 持久化保存在 data 目录，`abx uninstall` 同样不删除。

### 3.2 注册表（`sessions.json`）

```json
{ "version": 1, "sessions": { "<name>": { "cookieSync": true, "kind": "managed"|"external", "cookieSource": "mac-1", "profile": "node:mac-1", "updatedAt": 1700000000 } } }
```

- `abw` 仅在显式 `--state node:<source-uid>` 或 `--profile node:<source-uid>` 时进入 managed Cookie（刷新对应远端 source 快照）→ `managed` + `cookieSync=true`，且始终记录稳定 uid `cookieSource=<source-uid>`（即使该 uid 是默认 source）；`--profile node:` 额外记录 `profile="node:<source-uid>"`，用于活跃 session 复用与占用校验（同 session 不同 profile、同 profile 其他活跃 session、`--state` 接管均退出码 2；仍在占用托管 profile 的活跃 session 切换外部目标/原生 profile 也退出码 2，需先 close；活跃 session 的普通后续命令保留归属元数据）；未指定节点选择器时不注入 `--state`、也不写注册表（仅清理“已有归属且确认已不活跃”的条目）；
- `abw --no-cookie-sync` → `disabled`（`managed` + `cookieSync=false`，不注入）；活跃或活跃状态未知时保留已有 `cookieSource`/`profile`，再用 `--state`/`--profile node:` 即恢复 `true`。`ABX_NO_COOKIE_SYNC` 已移除（仅提示）。
- 原生 `--profile` / 显式 `--state` / `AGENT_BROWSER_STATE` → `disabled`（`managed` + `cookieSync=false`，清空来源与 profile）；
- `--cdp`（含 `node://`） / `--auto-connect` → `external`（不注入、不导出）。
- `--state` 只有在注册表 `cookieSource` 与本次一致时才允许继续；活跃 session 无来源记录（`--cdp`/原生 profile/旧版本启动）退出码 2，避免 watcher 按新来源把 Cookie 注入未知浏览器。
- 只有 `kind=managed && cookieSync=true` 的活跃 session 会被 `abx watch` / `abx inject --all-managed` 注入；不活跃条目会被清理。默认 watcher / `inject --all-managed` 加载默认/旧（`None`）分组与全部 source 分组，按 session 的 `cookieSource` 精确匹配；已知但加载失败记 `source-unavailable`，未知来源记 `other-source`；显式 `--source <uid>` 仍为单 source 模式，不匹配记 `other-source`。

### 3.3 CDP 注入

`abx-core::cdp` 把 `StateCookie` 映射为 `Storage.setCookies` 参数：`__Host-` 前缀强制 secure/`/`/无 domain；`SameSite=None` 非 Secure 降级 `Lax`；session cookie 不写 `expires`；`http://host:port` 端点先 GET `/json/version` 取 `webSocketDebuggerUrl`。每 500 条分块，每块 15s 超时，单块失败记入 `errors` 不中断后续块。`--json` 报告字段：`injected[]{target,session,cookies,chunks}`、`skipped[]{session,reason}`（`disabled`/`external`/`unregistered`/`other-source`/`source-unavailable`）、`errors[]{target,error}`。

### 3.4 配置

TOML，未知字段忽略；优先级 CLI > 环境变量 > 配置文件 > 默认值。字段：`agent_browser_path`、`state_path`、`sidecar_db`、`watch.interval_ms`（5000）、`remote.port`（9222，Chrome 调试默认端口）、`domain_allowlist`/`domain_blocklist`、`cookie.max`（3000）；`[node]`：`role`（`hub|node`，旧配置缺省时按形态自动迁移）、`id`、`description`（节点自述，最多 200 个 Unicode 字符，禁止控制字符，可空）、`listen`（默认 `127.0.0.1:7940`）、`advertise`、`node_key`（hub 与 node 都有）、`network_token`（仅 hub 角色自身 token）、`cookie_sync`（`off`/`source`/`sink`）、`chrome_access`（`all`/`allowlist`，默认 `all`）、`allowed_ports`（除 `remote.port` 与 sink 9998 外额外允许转发的端口）、`[[node.hubs]]`（`name`/`address`/`network_token`，可多个，审批后自动写回）、统一对端表 `[[node.peers]]`（`name`/`hub`/`node_id`（默认 `hub`）/`enabled`（默认 `true`）/`send_cookie`（默认 `false`，出站 cookie 权限）/`allow_chrome`（默认 `false`，入站 Chrome 权限））。旧 `[[node.cookie_targets]]` 在 `Config::parse` 中内存迁移为 `[[node.peers]]`（`send_cookie = true`；按名称及 `(hub, node_id)` 去重，非布尔 `enabled` 按关闭处理），旧 `abx node cookie` 命令与 `NodeCookieTarget` 类型已移除。域规则：精确 host、`.example.com` 或 `%.example.com` 后缀匹配，blocklist 优先。

### 3.5 CLI 输出与退出码

- 支持 `--json` 的命令统一 envelope：成功 `{"ok":true,"data":...}`；失败 `{"ok":false,"error":"..."}` 且退出码 1（参数用法错误退出码 2）。
- `doctor --json` 的 `ok` 表示不存在 `fail` 检查项，存在时退出码 1。
- `abx cookie setup-keychain` 完成平台授权/验证：macOS 提示输入登录密码 → 解锁 login keychain 并通过 `/usr/bin/security` 设置 Chrome Safe Storage partition（先合并重复条目并校验）→ 验证内置读取器导出成功；Linux 不输入密码，直接验证 Secret Service/keyring 可读并执行一次导出 → 写回 `cookie-source-state.json` 为 `ok`；授权失败会写回 `needs_authorization`（非授权类错误写 `error`），验证失败保持导出逻辑记录的状态，均返回非零退出码。旧 `abx agentcookie setup` / `abx agentcookie wizard set-keychain-access` 仅保留为弃用兼容别名并打印迁移提示（`--help` 输出新帮助）；其它 `abx agentcookie ...` 参数直接退出 2。
- `abw` 继承 agent-browser 的 stdio 与退出码，agent-browser 缺失退出 127。

### 3.6 生成文件与卸载

abx 生成的文件带 `# managed by abx`（plist 用 `<!-- managed by abx -->`）。`abx uninstall` 只删除带标记的文件并停用对应服务；非托管文件/用户自有配置保留并提示；skill 有 `SKILL.md.bak.*` 备份时恢复最新一份，否则删除；数据目录保留（旧版托管文件不主动删除）。

### 3.7 内置 Chrome Cookie 读取与钥匙串授权

`crates/abx/src/chrome_cookie/` 自带完整读取链路，不再下载或调用外部 `agentcookie` 二进制：

- `db.rs`：按平台只读 SQLite 打开 Chrome 默认 profile（macOS `~/Library/Application Support/Google/Chrome/Default/Cookies`；Linux `$XDG_CONFIG_HOME/google-chrome/Default/Cookies`（默认 `~/.config/google-chrome/Default/Cookies`），URI `mode=ro&immutable=1`），读取 cookies 行。
- `crypto.rs`：`PBKDF2-HMAC-SHA1(password, "saltysalt", iterations, 16)` 派生 AES-128 密钥，AES-128-CBC、IV 16 空格、PKCS#7。macOS `v10`：登录钥匙串密码、1003 次迭代；Linux `v10`：`peanuts`、1 次迭代（basic password store，无需 keyring），`v11`：Secret Service Safe Storage secret、1 次迭代。两平台均支持 Chrome 127+ 的 `SHA-256(host_key)` 32 字节前缀校验剥离；非 UTF-8 值 lossy 处理；空 `encrypted_value` 回退明文 `value`；其它/未来前缀（如 `v20`）显式报错。
- `dbsc.rs`：过滤 Google/YouTube 账号 session cookie（与旧 agentcookie 默认导出过滤一致；DBSC 绑定不可跨设备复用）。
- `keychain.rs`：macOS 通过 `/usr/bin/security`（而非 Security.framework）读取 Chrome Safe Storage 密码并设置 `apple-tool:,apple:` partition；带超时与进程清理、typed error（`Timeout`/`NoGrant`/`Locked`/`MissingItem`/`CommandFailed`/`SecretServiceUnavailable`/`UnsupportedPlatform`），错误摘要会对登录密码与 Safe Storage 密码脱敏。授权先用登录密码解锁 login keychain，再设置 partition，然后合并重复的 Safe Storage 条目（先读取现值，读取失败绝不删除；删除/重建中途失败会明确报告是否可能丢失条目），最后验证 `find-generic-password`。
- `linux_keyring.rs`：通过 `secret-service` crate（D-Bus Secret Service，面向 GNOME Keyring/libsecret）按 `application=chrome`（`chromium` 兜底）查询，优先精确标签 `Chrome Safe Storage`/`Chromium Safe Storage`，只读取 unlocked item、不主动触发解锁弹窗；locked/prompt 映射为 `Locked`（按需授权暂停），服务不可用/条目缺失等返回对应 typed error。KDE KWallet 暂不支持。
- `mod.rs`：`ChromeCookieReader` 通过 `SafeStorage` trait 解耦钥匙串/keyring，输出既有 `ExportedCookie` 格式（`same_site` 映射 none/lax/strict/unspecified）。macOS 在导出前读取钥匙串密码；Linux 按 Cookie 前缀懒加载密钥（明文/`v10` 不访问 keyring，遇到 `v11` 才读取 Secret Service 并缓存）。Google session cookie 在解密前过滤；单条 Cookie 解密失败会跳过并记录告警（不含 Cookie 值），不阻断其余条目。

`abx cookie setup-keychain`：macOS 在交互终端提示输入一次登录密码（`rpassword`，不落日志），完成 partition 设置后立即验证一次内置导出；Linux 无需输入登录密码，直接验证当前 Secret Service/keyring 可读并执行一次内置导出（`v10`/basic 不依赖 keyring）。成功后写回 source 状态 `ok`，失败保持 `needs_authorization`（非授权类错误写 `error`）并返回非零。首次在 macOS source 上开启 `send_cookie` 时仍会自动触发该流程；Linux 不做强制授权弹窗，若后台导出遇到 `v11` keyring 锁定则暂停并在 `abx cookie setup-keychain` 中提示先解锁。`abx doctor` 的 source 检查项为 `chrome-cookies`（支持平台且 Chrome Cookies 数据库存在时 ok；Linux 额外提示支持 Secret Service v11 与 basic/v10；macOS 还需 `/usr/bin/security`；否则 warn）。详见 ADR 0029 与 ADR 0030。

### 3.8 常驻服务

- `abx init --as hub|node` 统一安装节点网络服务：Linux 写 `abx-hub.service` / `abx-node.service`，macOS 写对应 LaunchAgent。
- cookie sink（hub 与 Linux node 默认）不再依赖 agentcookie：sink 服务由 `abx hub` / `abx node` 自身在 `127.0.0.1:9998` 提供；额外安装 `abx-watch.service`（`abx watch`，Linux）或 `com.yinhangfeng.abx-watch` LaunchAgent（macOS）。`WorkingDirectory=%h`、`Environment=PATH=<通用默认值>`；执行 `systemctl --user daemon-reload` 与 `enable --now`；`launchctl bootstrap` 失败降级为警告并打印手工命令。
- cookie source（macOS node 默认；Linux 需显式 `--cookie-sync source`）不安装任何外部 source/sink 服务或逐目标 LaunchAgent：`abx init` 仅配置 source 并安装 `abx-node`，读取实现已内置于 abx（无需外部二进制或 blocklist 配置）；快照导出与推送由常驻的 `abx node` 内置 source worker 完成。`abx init` / 切换模式时会清理历史 abx 托管的 `com.yinhangfeng.agentcookie-source*.plist`、`com.yinhangfeng.abx-sink.plist`、`agentcookie-sink.service` 及不再需要的 watch 服务（仅清理带 managed 标记的文件，不动用户自有文件）。
- systemd 单元中的 `PATH` 为通用默认值（`/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:$HOME/.local/bin:$HOME/.cargo/bin`），nvm 等自定义路径需用户调整或设置 `ABX_AGENT_BROWSER`。

### 3.9 cookie 同步（abx 原生加密传输经节点网络）

source 在读取 Chrome 前先检查目标：只有 peer 已启用、已授权 `send_cookie` 且所属 hub 已取得 token，才需要导出。若没有这样的目标，就释放上一轮缓存的快照；重新授权时读取当前数据，而不是补发旧快照。

- hub 与 Linux node 默认 `cookie_sync = "sink"`：由 `abx hub` / `abx node` 自身在 `127.0.0.1:9998` 提供 sink 服务并 spawn source worker（仅 source 生效）；`node.allowed_target_ports()` 在 sink 模式下自动包含 9998（hub 角色同样自动允许），经节点网络鉴权后可被转发访问，不暴露公网监听。
- macOS node 默认 `cookie_sync = "source"`，Linux node 默认 `sink`（可显式 `--cookie-sync source`）：任意两个节点之间都可以同步 cookie，同步关系统一由 **`[[node.peers]]`** 表达（同时承载 cookie 与 Chrome 授权）。每条 peer 有唯一名称、所属已配置 `hub`（hub uid）、目标 `node_id` 显示名与目标稳定 `node_uid`（`hub` 表示 hub 自身）、`enabled`、`send_cookie`（本机是否向该对端推送 cookie，出站）与 `allow_chrome`（是否允许该对端连接本机 Chrome，入站，需目标 `chrome_access = "allowlist"`）；不再有 `listen_port` 字段和每目标独立本地端口。`abx node hub add <host:port>` 先握手发现 hub 当前显示名与稳定 uid 再保存连接关系，同时默认追加一个指向该 hub 自身、`send_cookie = false`、`allow_chrome = false`、名称尽量取 hub 显示名的 peer；`abx node hub remove` 按 uid 级联删除该 hub 的 peers；`abx node rename` / `abx hub rename` 修改显示名而不改 uid/密钥/审批/连接；`abx node describe [<text>|--clear]` 查看/设置节点说明（`[node].description`，最多 200 个 Unicode 字符，禁止控制字符），写配置后按当前角色重启本机 `abx-node` / `abx-hub`，随下一次 `Enroll` / `Register` 同步到 hub 注册表；`abx node peer list|add <name> <hub>/<node_id> [--send-cookie on|off] [--allow-chrome on|off]|set|on|off|remove` 管理；`abx node chrome-access [all|allowlist]` 设置本机入站 Chrome 策略。
- **source worker**（`cookie_watch::run_source_worker`，node 运行时在 `cookie_sync=source` 时 spawn；非 source 直接退出）：用 `notify` 监听平台对应的 Chrome Cookies 父目录（macOS `~/Library/Application Support/Google/Chrome/Default`；Linux `$XDG_CONFIG_HOME/google-chrome/Default`（默认 `~/.config/...`）），只处理 `Cookies` / `-wal` / `-journal` / `-shm`，500ms debounce 后检查 DB 签名（四个文件的 mtime + size + 首尾各 4 KiB 采样哈希）；变化时用内置 `ChromeCookieReader` 读取本机 Chrome Cookies（SQLite 只读 + 钥匙串/keyring 解密 + DBSC 过滤）得到 `ExportedCookie` 列表。启动立即推一次；之后 30 秒最小推送间隔、30 秒 baseline（每次检查 DB 签名、补发失败 target、处理退避到期），baseline/fallback 统一受最小间隔约束；watcher 不可用时降级 3 秒 fallback poll，运行中每 5 分钟重建一次。对每个 `enabled && send_cookie` 的 peer（且所属 hub token 非空），按 `peer name` 记录已推送签名（hub 地址 + token + node_id + 快照 hash），仅在快照或配置/token 变化时推送；空快照 `"[]"` 也会推送以清空该 source 的 cookie；推送失败记录日志并按 30s→60s→…→30m 退避。export 前后各取一次 DB 签名，导出期间再变化会设置 `retry_export`。**钥匙串/keyring 未授权处理**：读取/解密命中 `KeychainError::Timeout / NoGrant / Locked`（macOS Chrome Safe Storage 超时、未加入 partition、access denied、login keychain locked；Linux Secret Service 锁定/需要 prompt 等）时，状态写为 `needs_authorization` 并附平台对应的 `abx cookie setup-keychain` 提示。macOS 在读取到该状态时跳过导出，避免按事件/baseline 反复触发系统弹窗，需 `abx cookie setup-keychain` 成功后写回 `ok` 再恢复；Linux 不暂停后台，baseline/事件会周期重试，keyring 解锁后自动恢复（也可运行 `abx cookie setup-keychain` 立即验证）。其它导出失败写 `error`，成功写 `ok`；`lastError` 经清洗并截断，不记录 Cookie 值。详见 ADR 0020 / 0027 / 0029 / 0030。
- **传输与加密**：source 用 `open_tunnel(hub_addr, token, target_node, 9998)` 经节点网络直连或 hub 中继到目标 node 本地 `127.0.0.1:9998`。由于不引入 AEAD 依赖，应用层采用自实现 SHA-256 CTR 风格密钥流 + HMAC-SHA256（encrypt-then-MAC）：token 经域分离 `abx-cookie-sync-v1\0` + purpose(`enc`/`mac`) + `\0` + token 派生 256 位子密钥，随机 16 字节 nonce，MAC 覆盖 version/source_id/nonce/ciphertext；帧为 4 字节大端长度 + JSON `CookieEnvelope {version, sourceId, nonce, ciphertext(hex), tag(hex)}`，上限 32 MiB。sink 依次用当前配置的 `node.network_token` 与各 `[[node.hubs]].network_token` 尝试验证/解密（hub 角色还包括 token 文件兜底），支持多 hub 不同 token，且完全不依赖旧版 agentcookie 的 `shared_secret`。
- **sink 服务**（`serve_cookie_sink`，在 node/hub 启动时若 allowed_ports 含 9998 且存在 cookie_home 则绑定 `127.0.0.1:9998`）：每次请求实时读取 `config.toml` 获取最新 token（兼容 hub token 轮换），单连接处理超时 20s；**sink 不按来源节点做白名单**，是否推送由 source 节点 `send_cookie` 决定（安全边界在源节点出站，而不是接收端），因此来源节点的 `allow_chrome` / 接收端 peers 不影响 cookie 接收；认证成功后按 `source_id`（source 的稳定 uid，`validate_source_id` 只允许 `[A-Za-z0-9_.-]`、长度 ≤64、不得为 `default` 或 `.` 开头）写入 `<home>/.agentcookie/sources/<source_id>/cookies-plain.db`；source 可附带旧显示名 `legacySourceId`（不参与 MAC），sink 在认证成功后把仍指向该旧显示名的 `sources/default` 指针原子迁移到新 uid。写入采用临时文件 + 原子替换（0600，目录 0700），每次推送完整快照替换该 source 的 sidecar，Chrome 兼容 `cookies` 表 schema（空快照也能清空该 source）；首个成功推送的 source 用 `OpenOptions::create_new` 原子写入 `<home>/.agentcookie/sources/default` 且之后不再改变；其他 source 的快照也独立保存；目录 `0700`，sidecar `0600`。sink 回一行 JSON `{ok, error?, default, cookies}`。
- **默认 source 与多 source 使用**：默认 source（或尚无默认标记时回退 `loaded.sidecar_db()` / `ABX_SIDECAR_DB`）的 sidecar/state 路径保持兼容（`~/.cache/abx/state.json`）；其他 source 及所有显式节点选择器的 state 为 `~/.cache/abx/states/<source_id>.json`。`abw` 用 `node:` 命名空间选择 sink 上的远端 source：`abx_core::wrapper::NodeNamespace` 解析 `--state node:<uid>` 与 `--profile node:<uid>`（含等号写法）并校验 uid（不能为 `default`、`@local`、本机 `[node].id`、前导 `.`/`-`、非法字符或超长，退出码 2），消费 `node:` 参数不向 agent-browser 透传；其余 `--state <path>` / `--profile <name|path>` 原样透传给 agent-browser。`--state node:` 与 `--profile node:` 互斥，且都不能与原生 `--profile`/`--state`、`--no-cookie-sync`、`AGENT_BROWSER_STATE`、外部目标同时使用（退出码 2）；旧 `--cookie-source` 与 `ABX_COOKIE_SOURCE` 已移除并返回迁移提示（退出码 2）。`--state node:<uid>` 刷新后注入原生 `--state <cache>/states/<uid>.json`（显式 uid 始终稳定路径），无快照退出 1；`--profile node:<uid>` 自动创建 `<data_dir>/profiles/node/<uid>`（0700，拒绝符号链接/非目录），替换为 `--profile <绝对路径>` 并在启动前用最新 state 静默 bootstrap（保留命令前后出现的全局 launch flags；无快照/刷新失败非 strict 告警后用本地/空 profile 继续，strict 退出 1；bootstrap 失败非 strict 告警继续、strict 退出 1）。省略节点选择器时不注入任何远端 Cookie（plan disabled，普通命令不写注册表），不再按 sink 角色默认使用首个/默认 source。默认 source 指针只服务未指定 `--source` 的 `abx sync` / `abx watch` / `abx inject` 以及未记录 `cookieSource` 的旧 session；`abx sync [--source]`、`abx watch [--source]`、`abx inject [--source]` 仍按 sidecar source 解析路径；默认 `abx watch` / `abx inject --all-managed` 监听并扫描全部 source，按每条 session 的 `cookieSource` 精确匹配注入，`--source <uid>` 保持单 source 匹配并跳过不匹配项（`other-source`）；`abx status` 输出 `defaultCookieSource` 与 `cookieSources` 列表（各 source 的 `updatedAt` / `snapshotAt` / `cookies` / sidecar 路径）；sink 可用 `abx cookie pull --node <uid|显示名>` 通过 hub 控制面让 source 立即补推一次，`abw --state/--profile node:<uid>` 按 `ABX_COOKIE_MAX_AGE_SECS`（默认 120 秒，负数/非数字回落默认）自动补拉（ADR 0028）。
- **外部目标与本机端点发现**：原生 `--cdp <port|url>` / `--auto-connect` 原样透传，不注入、不刷新。`abw --cdp node://<id>[:port]` 由 `abw` 消费：解析 hub/节点/端口后，为每个 session 维护常驻本地转发器（ADR 0023），把目标改写为 `--cdp <本地端口>` 或（目标节点返回 `chrome_ws_path` 时）`--cdp ws://127.0.0.1:<本地端口><path>`；同 session 后续命令复用同一连接。Chrome 144+ 的远程调试授权按新的浏览器级 CDP 连接确认，首次建连、新 session、`close` 后重开或转发器/agent-browser daemon 重建时仍会在目标机器要求点击「允许」，不是按 `abw --session` 名称确认；CLI 在检测到新版端点时打印提示，不自动点击或绕过。`abw` 不再为任何目标追加 `--pin-tab`，需要固定 tab 时由使用者自行传入（原生 `--pin-tab` / `--no-pin-tab` 原样保留）。
- **同机登录态与安全边界**：`abw` 不读取本机 Chrome、不调用外部 `agentcookie` 二进制（读取器已内置于 abx）、不写本地 `@local` state；同机 Chrome 登录态使用 agent-browser 原生 `--profile <name|path>`（复制 profile 为临时只读快照，支持独立 session；`abw` 原样透传且不触发远端 Cookie 注入，省略节点 profile 时任何角色都不注入）或 `--cdp`/`--auto-connect`。source 节点调用内置 Chrome Cookie 读取器仅由常驻 source worker 在存在 `enabled && send_cookie` 目标时执行；无可用目标不读 Chrome 的优化保留；是否向远端推送仍完全由 `send_cookie` 控制。显式 `--state`/`AGENT_BROWSER_STATE` 与 CLI Cookie 参数互斥（env `ABX_*` 在外部目标/显式 state/`--no-cookie-sync` 下不解析，不破坏这些命令）；外部目标 `--cdp`（含 `node://`）/`--auto-connect` 最多一种且与 CLI Cookie 参数互斥（退出码 2）。
- `--cookie-sync source|sink|off` 可覆盖默认；`abx init --as node` 不再接受 `--hub`，如需连接请用 `abx node hub add`；旧的 `--cookie-target`、独立 `source`/`sink`/`sink-only`/`runner` 角色、`abx relay`、`abx remote`（反向 SSH 隧道与 setup/uninstall）及手工 `--token`/`ABX_NODE_TOKEN`/`ABX_NODE_KEY` 均已移除。已移除外部 `agentcookie` 依赖与命令透传；旧 `abx agentcookie setup` / `abx agentcookie wizard set-keychain-access` 仅作为 `abx cookie setup-keychain` 的弃用兼容别名，其它参数直接退出 2；不再提供远程同步、`shared_secret`、`sink.yaml`/`source.yaml` 或代理守护进程；`refresh_cookie_sync` / `refresh_cookie_sync_for_token` 作为兼容 no-op 保留。
- 限制：source 的 `source_id` 取节点稳定 uid，不同节点不再因显示名相同共用目录；旧版按显示名遗留的 sidecar 目录保留，默认指针随首次认证推送迁移；默认 source 以“首个成功推送”为准而非严格“首个建立连接”；`serve_cookie_sink` 仅支持单机一个 `cookie_home`；同一台机器上 hub 与 node 共用 HOME/配置时需避免共享同一 node_key（会导致 uid 相同，应以独立角色配置运行）；`sameSite` 导出 none/lax/strict/unspecified，sink 兼容旧值 `no_restriction`。

### 3.10 skill

- **abx 自身 skill**：`crates/abx/skills/abx/SKILL.md`（编译时 `include_str!` 进二进制，`skill::EMBEDDED_ABX_SKILL`），遵循 writing-for-agents：frontmatter `name: abx`、description 覆盖安装 abx / hub-node 接入与审批 / cookie 同步 / 远程 Chrome / 诊断触发分支、`allowed-tools: Bash(abx:*), Bash(abw:*), Bash(npm:*), Bash(ssh:*)`；正文含接通机器工作流（安装 → hub → node → 审批 → 验证）、使用链路（登录态复用、远端 Chrome）、诊断与边界，`abw skills get core` / `abx --help` 等环境指针渐进披露长参考，末尾 `<!-- managed by abx -->`。`abx skill show [--json]` 只读输出（`--json` 附 `name/source/content`，`source` 固定 `"embedded"`），不落盘、不安装；`abx` 不提供 skill install/uninstall。
- **abw 改版 agent-browser skill**（最初设计）：`skill::preview_abw_skill` / `skill::install` 优先读取已安装 agent-browser 包的官方 `skills/agent-browser/SKILL.md`（兼容符号链接与 canonicalize 路径；找不到时用 `BUILTIN_STUB`），`transform_skill` 一次性把 `agent-browser` 替换为 `abw`、改写 frontmatter `name` 为 `agent-browser`，并追加 `## abx 扩展` 章节（默认同步与关闭、session 规范、不同步场景、`abx watch`/`inject`、节点网络 `abw --cdp node://` / 本机 `abw --cdp <port>`、`abx doctor`/`status` 排错、仅 cookie/DBSC 局限）与 `<!-- managed by abx -->` 标记。`abw skill install [--force] [--dry-run]` 写入 `~/.agents/skills/agent-browser/SKILL.md`（已有且未 `--force` 报错，覆盖前备份 `SKILL.md.bak.<ts>`）；`abw skill uninstall [--dry-run]` 恢复最新备份或删除；`abx init` / `abx uninstall` 复用同一逻辑自动安装/恢复。`doctor` / `status` 检查默认 `agent-browser` skill 的托管标记。
- `abw` 的纯信息命令判定同时覆盖 `skills ...` 与 `session id ...`，保证 `abw skills get core` / `abw session id --scope worktree` 不触发 state 同步与 `--state` 注入；`abw skill ...`、`abw nodes ...`、`abw cookie-sources ...` 在 wrapper 入口直接拦截处理，不触发 state 同步。
- `abw --session-scope <worktree|cwd|git-root|off>`（或 `ABX_SESSION_SCOPE=<scope>`，CLI 优先）是 opt-in：作用域非 `off` 且未显式传 `--session` / `AGENT_BROWSER_SESSION`、也不存在 `--session`/`--session=` 标志（含悬空形式）时，调用 `agent-browser session id --scope <scope> --prefix abw-<scope>` 生成 session id，并在透传参数前注入 `--session <id>`；该 session 写入注册表：managed 模式参与 `abx watch` 增量注入，`--no-cookie-sync` / 显式 `--state` / 外部 Chrome 目标下仍套用 session 隔离但分别记为 disabled / external 且不做 Cookie 注入；推导失败或返回空/非法 id 时告警“回退到默认 session（未做隔离）”并在注册表顶层记录 `sessionScopeFallback`（`scope`/`updatedAt`；若存在已注册 session 条目则同时标记该条目）；id 校验允许 `[A-Za-z0-9_.-]`（1–128 字符，不能以 `-`/`.` 开头），推导子进程超时 10s；`--cdp` 等外部目标同样适用（记为 external）。`worktree` 在非 git 目录按 agent-browser 逻辑回退 cwd 哈希，`git-root` 在非 git 目录报错后回退默认 session。信息命令不触发推导且不解析 `ABX_SESSION_SCOPE`。

### 3.11 诊断与状态

- `doctor` 检查项：`config`、`agent-browser`（缺失 fail）、`chrome-cookies`（仅 source 角色检查：非 macOS/Linux、macOS 缺少 `/usr/bin/security` 或 Chrome Cookies 数据库时 warn；否则 ok）、`cookie-source`（仅 source 且状态文件存在时检查：`needs_authorization`/`error` 报 warn 并提示 `abx cookie setup-keychain`，`ok` 报 ok）、`sidecar`（检查默认 source 的 sidecar 并提示确认 abx node/hub 已运行且 source 已推送）、`state`（解析失败 fail）、`registry`、`service`（检查 `abx-watch`/`abx-hub`/`abx-node` 的 LaunchAgent 或 systemd user 单元，不再检查历史 agentcookie-source/sink）、`node`（缺 node_key 且无 network_token 时 warn；有凭据但无 hubs 且未安装 node/hub 服务时 warn）、`skill`；配置损坏时 `config::load_lenient` 退回默认并报告 fail；单项异常不影响其余检查。
- `status` 输出（camelCase）：`state{path,exists,modifiedAt,count}`、`sidecar{...}`、`registry{path,entries,activeManaged}`、`lastInject{lastInjectAt,sessions,cookies}|null`、`defaultCookieSource`、`cookieSources[{id,default,updatedAt,snapshotAt,cookies,sidecarDb}]`、`cookieSourceState{status,updatedAt,lastSuccessAt,lastError,hint}|null`、`node{role,uid,id,listen,hubs[{uid,name,address,hasNetworkToken}],peers[{name,hub,nodeId,nodeUid,enabled,sendCookie,allowChrome}],hasNetworkToken,hasNodeKey,cookieSync,chromeAccess}`、`skill{name,path,installed}`。watcher 在非 dry-run 且实际有注入时写 `watch-state.json`。

### 3.12 节点网络（v0.2，含 2026-12-20 安全/可靠性加固与 2026-12-21 小步加固）

- **模型**：每台机器运行同一套 `abx`，一个固定地址节点充当 `hub`（同时也是普通节点）；其余节点运行 `abx node` 主动连接 hub 注册，保持控制长连接（心跳 + 断线指数退避重连）。任意节点都可以作为 `abx connect` / `abw --cdp node://` 的发起端。
- **多 hub 连接（ADR 0021）**：node 可在 `[[node.hubs]]` 中配置多个上游 hub（`uid`、`name` 显示名快照可重名、`key_salt` 旧配置迁移盐、`address`、审批后自动写回的 `network_token`）；`abx node` 为每个 hub 维护独立控制连接、心跳/重连、从 `node_key` 按 hub uid（旧配置按 `key_salt`）派生的独立申请密钥与 token 槽位，多个 hub 任务及不同 `abx` 进程通过 `.lock` 进程间锁串行化对 `config.toml` 的读改写。`abx node hub add <host[:port]>|list|remove <uid|name|address>` 管理连接（`add` 通过 `HubInfo` 握手发现当前显示名/uid，同名并存的 hub 需用 uid/地址消歧），`abx node peer add|list|set|on|off|remove` 管理统一对端授权表；`abx node rename` / `abx hub rename` 修改显示名而稳定身份不变。
- **hub 作为一等 node（ADR 0019 / 0021）**：`NodeConfig.role` 区分 `hub`/`node`；`abx init --as hub` 与启停流程为 hub 保留/生成 `node_key` 与由 key 派生的稳定 `uid`，hub 是 self-approved（不写 `hub-nodes.json`）。客户端命令统一由 `node_client::resolve_uplinks` 解析路由：普通 node 取 `[[node.hubs]]`（`source_node` 为节点稳定 uid，按 hub uid/`key_salt` 派生 key）；hub 生成一条 self-uplink（名称 `[node].id`，地址由 `[node].listen` 回环映射 `0.0.0.0`→`127.0.0.1` / `::`→`::1`，具体非回环监听明确报错，线协议 `source_node = <hub uid>`，token 用 `[node].network_token`，key 按自身 uid 派生；管理/peer 目标仍可用 `"hub"` 别名）。`abx hub` 启动与客户端加载会对旧 hub 配置（缺 `role`、无 hubs、有 token、缺 `node_key`）持锁原子补齐 `role = "hub"` + `node_key`（0600，保留 id/listen/token/peers/审批、不轮换 token、幂等，不改普通 node/混合配置）。`abx connect`、`abw nodes`、`abw --cdp node://` 共用统一 uplink 选择与身份；`abx node hub list` 展示 hub self-uplink，`hub add/remove` 在 hub 角色拒绝；`abx status` 输出 `role`，`doctor` 检查 hub `node_key` 并展示 self-uplink。
- **免 token 审批入网（ADR 0011）**：`abx init --as node` 本地生成 32 字节随机 `node_key` 并写入 `[node].node_key`（0600，无环境变量覆盖），新节点 `[[node.hubs]]` 初始为空；通过 `abx node hub add <host[:port]>` 发现并添加 hub 后，node 守护进程对每个 hub 发送 `enroll {node_uid,node_id,description,node_key,listen_port,advertise}`，hub 把申请写入 `<data_dir>/hub-nodes.json`（0600、进程锁 + 原子写，仅保存密钥 SHA-256 摘要）并保持 `pending`。管理员执行 `abx hub pending` 查看、`abx hub approve <id>` 批准、`abx hub revoke <id>` 吊销、`abx hub nodes` 查看全部（pending/nodes 均显示节点说明）；批准后节点下次重试收到 `enroll_ok {token}`，原子写回对应 `[[node.hubs]].network_token` 并转入正常 `register`。`pending/revoked` 节点注册被拒绝；`Enroll` 限速分两个维度：格式非法申请每 IP 60 秒窗口 30 次（超限封禁 60 秒），总请求每 IP 60 秒窗口 240 次（超限封禁 60 秒，防止合法格式请求刷爆注册表）；合法的 `pending` 重试不累计非法计数；注册表最多登记 4096 个节点；`Register` 先校验 `node_key` 格式再查注册表；已建立控制连接每 5 秒复查注册表，吊销在 5 秒内断开；`revoke` 同时轮换 hub 配置中的共享 token，运行中 hub 鉴权读取最新配置，其他已批准节点遇 `token 无效` 时清空旧 token 并用 `node_key` 自动重新入网，被吊销节点被拒绝。注册表 `NodeRecord` 增加 `node_uid`，审批与密钥摘要按 uid 绑定；旧注册表缺 uid 时按 `node_id` + 唯一 `key_hash` 自动迁移；同 uid 改显示名保留 approved/revoked 与密钥，但显示名仍须网络内唯一（不能与 hub 当前显示名、保留字 `hub` 或其他节点重名）且不同密钥不能占用同一 uid；吊销后换 uid 申请同样拒绝；只有 hub 已批准（approved）的登记节点可注册，未登记节点即使持有共享 token 也被拒绝（不再兼容手工 token 模式）。
- **信任模型与资源授权（ADR 0017 + ADR 0018 + ADR 0019）**：hub 审批即信任，不做传输层加密（跨不可信网络由 WireGuard / Tailscale / SSH 承担）；资源授权分两个方向：cookie 由源节点 `[[node.peers]].send_cookie` 决定是否推送（出站安全边界），接收端 sink 不做来源白名单；hub 与 node 一样可配置 `cookie_sync = "source"` 并启动 source worker（经 self-uplink 推送）；sink 收到的 `source_id` 为发送节点自报（协议未向 sink 传递发送端认证身份，属已批准节点信任模型内风险，接收日志记录 source 标识；sidecar 写入带跨进程锁）；Chrome 访问由目标节点 `[node].chrome_access` 与 `[[node.peers]].allow_chrome` 决定（入站边界）。默认 `chrome_access = "all"` 表示所有已批准节点都可访问本机允许转发端口；切到 `"allowlist"` 后仅 `enabled && allow_chrome` 且 `hub`/`node_id` 匹配的来源可访问本机 Chrome（cookie sink 9998 仍豁免，由 `send_cookie` 控制）。Hub 对 `Register`/`Authorize`/`ListChrome` 校验 `node_key` 派生身份（hub 自身来源为 hub uid，仅允许本机回环，并须匹配 hub 自身 `role = "hub"` + `node_key` 派生的非空密钥摘要；`GrantStore` 对所有来源统一要求非空来源密钥摘要）；`Error`/`RelayFailed` 响应携带可选 `grant_required` 结构化标记（缺省 `None` 兼容旧对端），客户端优先按标记判断是否申请 grant，仅在旧对端缺字段时回退文案匹配；allowlist 目标通过 hub 向目标请求并签发一次性 grant（30s TTL，绑定 hub/source/来源密钥摘要/port，最多 1024 条，满额淘汰最早过期条目），目标节点每次实时读取配置与允许端口白名单并复核（配置读取/解析失败时 fail-closed），并在直连/中继消费 grant 时校验呈现者的 `source_node` 与 `node_key` 摘要（校验失败不消耗 grant），消费一次即失效；直连与中继路径都需携带 grant。
- **默认监听与暴露面**：`DEFAULT_NODE_LISTEN = 127.0.0.1:7940`（仅回环）；跨机直连需显式 `--listen 0.0.0.0:7940`。监听非回环地址时启动日志提示「明文 TCP，仅限可信局域网 / WireGuard」。hub、node 直连监听、本地转发器各自最多 256 个并发连接（`Semaphore::try_acquire`，超限丢弃并记日志）；每节点中继任务并发上限 256。握手超时 5s；同一来源 IP 60s 内鉴权失败 10 次封禁 30s（成功鉴权清零）。
- **协议**（`abx-core::node::{NodeEnvelope, NodeMessage}`，单行 JSON，`type` 字段 snake_case；协议版本 **v3**；外层信封含 `version`（当前 3，不支持版本直接断开）与可选 `req_id`（请求生成、响应原样回显并在客户端校验）；握手后同一条 TCP 连接进入裸字节流，逐字节读到 `\n`，控制行上限 64KiB）：
  - `enroll` / `enroll_pending` / `enroll_ok` / `enroll_rejected`：节点本地密钥申请加入与 hub 审批结果（见上）。
  - `register` / `register_ok`：节点注册（token、node_uid、node_id、`description`、`node_key`、listen_port、可选 advertise；响应带 hub_id/hub_uid）；hub 先校验共享 token（或轮换后的最新配置 token），再校验 `node_key` 与审批记录 `key_hash` 匹配（`registration_allowed_with_key`：未登记、`pending`、`revoked`、密钥不匹配均拒绝），并校验 `node_id` 格式、`listen_port != 0`、`advertise` 为合法 `host:port`；记录直连地址（advertise，否则来源 IP + listen_port）。同 uid 新连接顶替旧连接并更新显示名（记录日志）；同 uid 改名不重置审批/密钥；显示名冲突拒绝注册；控制连接每 5s 复查审批/key/token。
  - `hub_info` / `hub_info_ok`：`abx node hub add` 握手发现 hub 当前显示名与稳定 uid。`lookup` / `lookup_ok`：按 uid（或已登记且唯一解析的显示名，`hub` 别名指向 hub 自身）查询目标节点在线状态、直连地址与稳定 `node_uid`；未登记/缺 uid 的旧节点返回「未找到节点」或迁移提示。
  - `authorize` / `authorize_ok`：连接方向 hub 提交 `{token, source_node, node_key, target_node, target_port}` 申请访问目标 Chrome；hub 校验来源身份（`source_node == <hub uid>` 仅本机回环允许且须匹配 hub 自身派生密钥摘要；普通节点需合法 uid 且 `node_key` 匹配 approved 记录；均取出非空 `source_key_hash`），`target_node` 为 hub 自身时用 hub 自身策略判定并签发 grant，否则向在线目标节点发 `access_request`（含 `source_key_hash`）等 5s 取 `access_decision`，成功返回 `{grant, expires_in_secs}`。
  - `access_request` / `access_decision`（hub → 目标节点控制连接）：`access_request {request_id, source_node, source_key_hash, target_port}`；目标节点按**当前配置**调用 `ChromePolicy::decide(hub_uid, source_node_uid, target_port, allowed_ports)`（按 hub uid + peer `node_uid` 匹配，兼容旧 `node_id`） 判定；允许则内部 `GrantStore::issue` 生成一次性随机 grant（绑定来源身份与密钥摘要）返回，否则返回 `Forbidden` 及原因。
  - `access_probe` / `access_probe_result`：hub 向目标节点探测“当前来源是否被允许 + 本机 Chrome 端口是否监听（300ms）+ 可选 `chrome_ws_path`（允许且监听时读取本机 `DevToolsActivePort`，校验端口与 `/devtools/browser/<id>` 路径）”；仅允许 `allowed` 节点探测，结果用于 `list_chrome`。旧节点缺少 `chrome_ws_path` 时客户端回退旧版 `/json/version` 端口发现。
  - `list_chrome` / `list_chrome_ok`：`abw nodes` 查询；校验 token 与 `source_node`/`node_key` 身份后，hub 返回自身与全部 approved 节点的 `ChromeNodeInfo {node_id, node_uid, description, online, allowed, chrome_port, chrome_listening, chrome_ws_path?, message}`（排除来源自身），按显示名排序；可选字段缺省时旧对端仍可解析。
  - `connect` / `connect_ok`：直连目标节点的监听端口并指定 `target_port`，消息为 `{token, source_node, node_key, target_port, grant?}`；校验 token、目标端口白名单；若目标 `chrome_access = "allowlist"` 且端口非 9998，必须携带合法且绑定本目标/hub/来源/来源密钥摘要/端口的一次性 `grant`，消费时校验呈现者 `source_node` 与 `node_key` 摘要（不匹配返回 `Forbidden` 且不烧毁 grant），消费后按当前策略复核；随后 2s 超时内连接目标本地 `127.0.0.1:target_port`，裸字节转发。
  - `relay_open` / `relay_open_ok`：直连不可达或无直连地址时向 hub 申请中继；携带 `{token, source_node, node_key, target_node, target_port, grant?}`；目标 `hub` 别名按 hub uid 映射为 hub 自身，目标为 hub 自身时 hub 校验自身白名单/allowlist grant（含呈现者身份）并直接连接本机 `target_port`；中继到普通节点时 hub 仅认证 token 并转发 `relay_request {stream_id, source_node, node_key, target_port, grant?}`，由目标节点校验自身白名单、消费并校验 allowlist grant（来源绑定 + 当前策略），再把 `relay_join` 回连 hub 配对。hub 用 CSPRNG（`getrandom`）生成 16 字节随机 `stream_id`（32 位 hex）。
  - `relay_request`（hub → 目标节点控制连接，含 `source_node`、`node_key`、`grant?`）/ `relay_join {token, stream_id, node_id}` / `relay_join_ok`：目标节点收到 `relay_request` 后校验白名单、allowlist grant（来源身份绑定 + 一次性消费 + 当前策略复核）与本地端口，再回连 hub 发送 `RelayJoin`；hub 要求 `node_id` 必须等于该 `stream_id` 记录的 `target_node`（不匹配时拒绝且不消耗待配对项），配对成功后在 hub 上双向复制两条 TCP 流；晚到/过期 `RelayJoin` 回错误后显式关闭 socket。
  - `relay_failed {stream_id, message}`（目标节点 → hub 控制连接）：目标节点端口不在白名单、本地端口不可达、回连/加入失败时立即回传，hub 立即把错误发给发起方（不再等满 15s 中继超时）；`pending_relays` 记录过期时间，在失败、取消、超时、新请求/加入时惰性清理，节点离线分支统一清理。
  - `ping` / `pong`：控制连接双向心跳，每 10s 发送一次；35s 未收到任何消息即断开（node 断开后按 2s→4s→…→30s 指数退避 + 0–500ms 抖动重连，连接稳定 ≥10s 重置退避）。hub 正常退出/优雅关闭时通知已注册节点断开。
  - `error`：token 错误、节点不在线、目标端口不在允许转发列表、advertise 非法等。`token` 比较为常量时间（SHA-256 + 逐字节异或累计）；协议解析错误不回显原始行，避免 token 进入日志；空 token 在 hub/node 入口直接拒绝。
- **端口白名单**：`[node].allowed_ports` 为额外允许端口；有效白名单 = `[remote.port]`（0 时回退 9222）∪ `allowed_ports` ∪（当 `cookie_sync = "sink"` 时的 9998）（去重排序）。默认只允许 `remote.port`（9222）及 sink 节点的 9998；端口 0 永远拒绝。目标节点在 `Connect` / `RelayRequest` 时校验自身白名单，hub 作为目标时在 `Connect` / `RelayOpen` 校验自身白名单。`ChromePolicy::decide` 先检查端口白名单，端口 9998 直接放行（cookie sink 不设来源限制）；`chrome_access = "all"` 放行所有已批准来源；`"allowlist"` 要求存在 `enabled && allow_chrome` 且 `hub`（hub uid）与目标 `node_uid`（兼容旧 `node_id`）匹配的 peer，否则返回 `Forbidden`。目标节点与 hub 每次新连接实时读取配置刷新 `chrome_access` 策略、`remote.port` 与 `allowed_ports` 白名单，配置读取或解析失败按 fail-closed 拒绝新访问；已建立的裸 TCP 转发不会因撤销 `allow_chrome` 强制断开（仅作用于新连接/新授权）。connect 客户端在直连被 allowlist 拒绝后，自动用本机 `[node].id` 与 `derive_hub_node_key(node_key, hub_name)` 向 hub `Authorize` 获取 grant，再携带 grant 重试直连/中继（`open_tunnel_with_identity`；`abx connect` 与 `abw --cdp node://` 均使用身份版本）；若携 grant 直连仍失败（grant 可能已被目标节点消费），改走中继时不复用旧 grant，而是按需重新 `Authorize` 获取新 grant。
- **连接选择**：`open_tunnel` 先向 hub `lookup`；有直连地址时尝试直连（总超时 900ms），失败或没有直连地址才走 hub 中继；每步日志输出到 stderr。`--once` 模式下转发中断会返回错误（非 0 退出）。
- **数据通道语义**：不设空闲超时（CDP/WebSocket 会话可能长时间静默），但数据连接启用 TCP keepalive（30s 空闲 / 10s 间隔 / 3 次重试）以避免 NAT 断链后的假在线；半关闭由 `copy_bidirectional` 保证，转发错误会记录日志（客户端 `--once` 会向上传播）。
- **`abx connect`**：默认监听 `127.0.0.1:0`（系统分配端口并打印实际地址；`--local` 可指定），每个本地连接建立一条到目标节点 `target_port` 的隧道并双向复制；`--once` 处理一个连接后退出。hub 由 `--hub <名称|地址>` 选择；只配置一个 hub 时可省略，多 hub 时省略会报错要求指定；token 取所选 hub 的 `network_token`；空 `--node` 或 `--remote 0` 退出码 2。
- **`abw nodes [--hub <HUB>] [--all] [--json]` / `abw cookie-sources [--json]`**：查询已改为子命令（根级 `--list-nodes`/`--list-cookie-sources` 移除）。前者通过统一 `NodeClient` 遍历选定 uplink（普通 node 为 `[[node.hubs]]`，hub 为其 self-uplink；缺省全部）用身份调用 `ListChrome`，默认只输出 `online && allowed`，`--all` 输出全部含离线/被拒绝与原因，JSON envelope `{ok, data:{nodes:[{hub,hubUid,nodeId,nodeUid,description,online,allowed,chromePort,chromeListening,chromeWsPath,message}]}, errors}`；`ok = 至少一个 hub 查询成功且无错误`，`ok=false` 时退出码 1（与文本模式一致）；输出前按 `(hub, node_id)` 排序节点、按 hub 排序错误；人读表在 `COOKIE` 后输出 `DESCRIPTION`（按字符截断，JSON 保留完整说明）；无 hub/缺 `[node].id`/`node_key` 退出码 2（与 `abx connect` 一致），未知 hub 或额外参数退出码 2；`--hub` 接受已配置 hub uid、当前显示名或 `host:port` 地址（多个同名 hub 匹配时报错要求消歧）。后者列出 sink 上可用 source（`collect_source_statuses`）与默认 source（供 `--state node:<source-uid>` / `--profile node:<source-uid>` 选择时参考），支持 `--json`，其他选项退出码 2。
- **`abw --cdp node://[<hub>/]<id[:port]>`**：为有效 session（显式 `--session` / `AGENT_BROWSER_SESSION` / 自动 `--session-scope`，缺省回退 `default`）维护一个 detached 常驻本地转发器（隐藏子命令 `abw __forwarder <spec>`，ADR 0023）。首次命令在 per-session 文件锁下启动子进程，仅监听 `127.0.0.1:0`（端口在该 session 生命周期内固定），把 pid/process_start/port/hub uid/node uid/selector/target port/chrome_ws_path/abw_version/created_at/last_used_at 原子写入 `<cache_dir>/forwarders/<sha256(session)>.json`（目录 0700、文件 0600，不含 token/node_key），启动规格 `<hash>.spec.json` 启动后删除。后续同 session 命令校验 PID+进程启动标识存活（排除僵尸进程）、`last_used_at` 及目标兼容（hub uid、目标端口；探测成功时 node uid 一致，旧节点/迟到 uid 按 selector 兼容；`chrome_ws_path` 变化或迟到解析只原地更新元数据复用同一端口；`ListChrome` 失败时保守复用同 hub/端口/selector 的存活转发器；abw 版本变化或隧道目标变化时停止旧转发器再新建），复用同一端口/端点并更新 `last_used_at`。命令用当前 uplink 的 `ListChrome`（2s 超时）按显示名或 uid 查找目标：online/allowed/chromeListening 且端口一致并返回 `DevToolsActivePort` 的 `chrome_ws_path` 时展开 `--cdp ws://127.0.0.1:<本地端口><path>`，否则回退 `--cdp <本地端口>`（是否 `--pin-tab` 由使用者决定）。转发器每条新本地连接在独立转发任务内通过 `spawn_blocking` 重新读取 `config::load_for_node_client`，按稳定 hub uid 解析当前 uplink/token/node_key 后再走现有隧道与 allowlist 一次性 grant 鉴权，不缓存凭据、不绕过鉴权，仅监听 `127.0.0.1` 并沿用 256 并发上限；每条命令以本地健康探活标记确认进程可服务（不触发远端隧道/grant），Linux 上通过 `/proc/net/tcp` 校验 loopback 对端 UID 与本进程一致（fail-closed），macOS 依赖本机单用户隔离。`abw [--cdp node://...] --session <id> close` 无论 agent-browser 退出码如何都尽力停止对应转发器并清理元数据（close 是纯控制命令，不注入 state/不刷新 Cookie/不写注册表，并跳过转发器创建与 `--cdp` 展开），`close --all` 停止全部；同 session 切到本机/`--cdp` 目标时也会先回收旧转发器。元数据每 200ms 校验归属当前 PID，元数据被删除/替换或收到绑定自身 PID 的停止标记即退出；空闲回收按活跃本地连接为 0 持续 TTL 计算（默认 3600s，`ABX_FORWARD_IDLE_SECS` 可覆盖，0 禁用并记录告警），停止等待超时后按进程组 TERM/KILL 兜底（发送前复核启动标识），停止失败保留元数据并报错；子进程 stderr 追加到 `<hash>.log`。通用 `.lock` 使用 OS 文件锁并保留锁文件，进程崩溃自动释放。使用统一 `NodeClient` 解析路由：普通 node 要求至少一个已配置 hub 且 token 非空，hub 角色直接用 self-uplink（无需 `[[node.hubs]]`）；仅一个路由可省略 `<hub>/`，多路由需用 `<hub>/<node_id>` 指定路由；外部目标 `--cdp`（含 `node://`）/ `--auto-connect` 最多一种，且任何外部目标不能与 Cookie 参数或显式 `--state` 同时使用（退出码 2）；`--pin-tab` / `--no-pin-tab` 不参与冲突校验。启动转发器要求配置 `[node].id` 与 `[node].node_key`（普通 node 按 hub 名派生；hub 按 self-uplink 派生 hub uid 身份密钥），缺失则报错退出（退出码 2）。`NodeSpec` 的 hub 段可填 hub 名或带端口的 `HostPort` 地址，node id 以非 `-` 开头且仅接受 `[A-Za-z0-9._-]+`，端口非 0，`mac-1:abc`、`a:b:1`、`mac-1:`、`-h`、`--cdp=node://-h`、`bad hub/mac-1` 均拒绝（退出码 2）。
- **模块结构**：`crates/abx/src/tunnel/{mod.rs,hub.rs,node.rs,client.rs,enroll.rs,tests.rs}`，共享编解码/信封/鉴权/限速/心跳/keepalive/`connect_local`/`bridge_or_log` 在 `mod.rs`，hub 注册与中继在 `hub.rs`，node 监听与控制连接维护在 `node.rs`，客户端与本地转发器/`abw` 转发循环（`serve_persistent_local_forwarder`）在 `client.rs`；`abw --cdp node://` session 级常驻转发器的元数据、子进程生命周期与锁在 `crates/abx/src/forwarder.rs`；通用 `.lock` 文件锁在 `crates/abx/src/lock.rs`，用于配置读改写、state 同步写入、session 注册表更新、节点审批注册表与 session 转发器生命周期。
- **限制/后续**：state/注册表/sidecar 的 0600/0700 权限加固仅在 Unix 生效（Windows 依赖用户目录默认 ACL）；节点网络控制与转发 TCP 无 TLS（依赖局域网 / WireGuard 等可信网络）；按 ADR 0018 + 0019，资源授权分为源节点 `send_cookie`（cookie 出站）与目标节点 `chrome_access`/`allow_chrome`（Chrome 入站），cookie sink 不按来源设白名单，仍不隔离同一 hub 内的恶意已批准节点；Chrome allowlist 依赖 hub 校验来源 `node_key` 并签发绑定来源身份/密钥摘要的一次性 grant，目标节点消费 grant 时校验呈现者身份与摘要并实时读配置复核；控制连接与数据面仍使用共享 `network_token`、`node_key` 在协议中明文传递（依赖可信网络），同 hub 内节点持 token 仍可尝试直接 `Connect`，会被 allowlist/grant 身份绑定拒绝；多 hub 不同 token 的 source 之间不做 sink 侧隔离；source 按节点稳定 uid 存储，不同节点不再因显示名相同共用目录；`node_key` 在 `Enroll` 中随明文协议传输、未做独立挑战签名；多 endpoint/profile/domain ACL、push 事件触发注入、本地 agent-browser 同步仍在后续计划中。

## 4. 与 PRD 草案的差异 / 已定决策

| 主题 | PRD 草案 | 已实现 |
| --- | --- | --- |
| 配置格式 | TOML 或 JSON | TOML（`~/.config/abx/config.toml`） |
| 分发 | GitHub Releases / npm 等 | npm `abx-cli` + 平台子包（`scripts/publish-npm.sh`）；GitHub Release 附 `abx-<tag>-<platform>.tar.gz` 与 sha256 |
| `abx init` | `abx init [--as <role>] [--dry-run]` | `--as hub\|node`（缺省 node），按平台自动配置 cookie source/sink（abx 原生同步），支持 `--cookie-sync`；node 本地初始化与 hub 连接解耦（`abx node hub add`，可多 hub），对端授权（cookie 出站 + Chrome 入站）由 `abx node peer` 与 `abx node chrome-access` 管理 |
| Chrome Cookie 读取 | 需要核实 release asset | 已内置 `chrome_cookie` 读取与钥匙串授权模块，不下载外部 `agentcookie`；旧托管二进制/配置不主动删除 |
| 远端初始化 | `abx remote setup` | 已移除；各机器独立 `abx init --as node` + `abx node hub add <host[:port]>` + hub 审批 |
| skill 来源 | 官方包或内置 | `abx skill show` 内置自身 skill（`crates/abx/skills/abx/SKILL.md`）；`abw skill install`/`abx init` 读取官方 agent-browser stub 生成改版并覆盖安装 |
| watcher 注入 | 全量或增量待定 | sidecar 变化时对活跃 managed session 全量 `Storage.setCookies`（分块 500） |
| 配对 | 已定 | 移除 agentcookie 远程同步与 `shared_secret`；abx 用节点网络 token 做快照应用层加密/HMAC 认证，sink 接受自身配置的所有 token（支持多 hub），token 轮换后实时读取最新配置 |
| 配置加载 | — | `abx doctor` 使用宽松加载，配置损坏不崩溃 |

## 5. 端到端验证清单（真实环境待复核）

本机（WSL2/CI 无真实 Mac/Chrome）无法执行真实下载与跨机链路，已完成 mock/离线测试与发布脚本演练。在有网真机环境按以下步骤验收：

1. 发布/安装：`npm install -g abx-cli` 或使用 release 产物；`abx --version`、`abw --version`。
2. 初始化节点网络：固定地址机器 `abx init --as hub`（默认监听 `0.0.0.0:7940`，自动生成内部 token）；Mac/Linux 机器 `abx init --as node` 后用 `abx node hub add <hub-host>:7940` 连接 hub（可多个）；hub 上 `abx hub pending` / `abx hub approve <id>` 后 `abx hub nodes` 显示 approved，节点自动上线。
3. cookie 同步：Linux hub/node 上 `systemctl --user status abx-watch abx-node`（或 `abx-hub`）均为 active，sink 只监听 `127.0.0.1:9998`；Mac 上 `launchctl print gui/$(id -u)/com.yinhangfeng.abx-node` 为运行态；源节点显式授权相应 peer 后，sink 侧 `~/.agentcookie/sources/<source_id>/cookies-plain.db` 与 `~/.agentcookie/sources/default` 生成，`abx status --json` 的 `cookieSources` 行数增长；多 source 推送同一 sink 时各自 sidecar 独立保留，默认 source 为首个成功推送者。
4. 同步与注入：sink 节点 `abx sync` 生成 `state.json`；`abw --session test open https://example.com` 后页面已登录；更新 Mac Chrome 登录态，`abx watch` 注入活跃 session；`abx status` 的 `lastInject` 更新；`abx inject --all-managed --dry-run` 仅列出 managed session。
5. 隔离：`abw --no-cookie-sync --session test-public open ...` 与 `abw --cdp 9222` / `abw --cdp node://...` 不出现在注入列表。
6. 远程 Chrome：目标机器开启 `chrome://inspect/#remote-debugging` 的 Allow remote debugging；任意节点执行 `abw --cdp node://<target> open https://example.com` 可用；`abx connect --node <target> --once` 可验证隧道；节点离线/恢复后自动重连。
7. skill：`abx skill show` 输出 `name: abx` 的自身 skill 且不落盘；`abw skill install` 写入 `~/.agents/skills/agent-browser/SKILL.md`（含 `Bash(abw:*)`、`## abx 扩展`、`<!-- managed by abx -->`），`abw skill uninstall` 恢复备份；`abx init` 自动安装并备份旧 skill。
8. 卸载：`abx uninstall` 仅移除带 managed 标记的单元/plist/配置，保留用户自写配置与数据目录（不主动删除旧版托管文件）；`abx cookie setup-keychain --help` 可用。

## 6. 已知限制

- 内置 Chrome Cookie 读取支持 macOS 与 Linux + 本机 Google Chrome 默认 profile（`Default/Cookies`）；自定义 profile/用户数据目录、Windows Chrome、Linux KDE KWallet 与未来 Chromium 加密版本（如 v20）不在当前支持范围内（后续版本格式会显式报错）。Linux `v11` 依赖已解锁的 Secret Service（GNOME Keyring/libsecret），`v10`/basic 使用 `peanuts` 不依赖 keyring。数据库以 `immutable=1` 只读打开，不读取尚未 checkpoint 的 WAL 数据。abx 自身负责跨节点快照传输、加密认证（节点网络 token 派生密钥）与 sink sidecar 写入，不依赖旧版 agentcookie 远程同步、`shared_secret` 或手工配对。
- macOS 钥匙串授权经 `/usr/bin/security` CLI 调用，登录密码与 Safe Storage 密码通过 argv 传递（进程列表中可见）且 `String` 未清零；`abx cookie setup-keychain` 不应在不受信任的共享主机上运行。旧 `ABX_AGENTCOOKIE*` 环境变量会被忽略并在启动时打印弃用告警。
- 只同步 cookie，不同步 localStorage / IndexedDB；DBSC 站点（如 Google）可能无效。
- CDP 注入只新增/覆盖 cookie，不删除浏览器中已存在但 state 中不存在的 cookie。
- 未支持 `wss://` CDP 端点（本地调试端点为 `ws://` / `http://`）。
- systemd 单元 PATH 为通用默认值，nvm 等自定义环境需手工调整。
