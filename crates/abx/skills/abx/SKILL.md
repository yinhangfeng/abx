---
name: abx
description: Set up and operate abx node networks (hub/node), Chrome cookie sync, and remote Chrome through abw. Use when installing abx on local or remote machines, initializing or approving hub/node membership, syncing Chrome login cookies to another machine, driving another node's Chrome, or diagnosing abx services, node, or cookie failures. 触发词：安装 abx、abx init、hub/node 接入、节点审批、cookie 同步、远程 Chrome、abx doctor。
allowed-tools: Bash(abx:*), Bash(abw:*), Bash(npm:*), Bash(ssh:*)
---

# abx

`abx` 把多台机器组成 hub/node 节点网络：Chrome 登录态由 source 节点的 abx 内置 Chrome Cookie 读取器在本机导出，快照由 abx 经节点网络加密推送到 cookie sink 节点，`abw`（agent-browser 的 wrapper）复用这些登录态，或经节点网络驱动另一台机器的 Chrome。本说明随 CLI 发布，可随时用 `abx skill show` 重新获取；命令全貌看 `abx --help` 与 `abx <command> --help`。浏览器动作的命令参考用 `abw skills get core` / `abw skills list` 动态获取，由 `abw` 的改版 agent-browser skill 提供。

## 接通机器（安装 → hub → node → 审批）

每台机器各自执行一次；若 agent 能访问多台机器（如经 SSH），在每台目标机器的 shell 中分别执行，`abx init` 必须在本机运行。

1. 在每台目标机器安装并确认版本：

   ```bash
   npm install -g abx-cli          # 预发布：npm install -g abx-cli@alpha
   npm install -g agent-browser    # 浏览器任务与 doctor 检查需要
   abx --version && abw --version
   ```

   完成标准：每台机器上 `abx --version` 与 `abw --version` 的版本号一致，两个命令都在 PATH 中。

2. 选一台地址固定的机器作为 hub 并初始化：

   ```bash
   abx init --as hub --description "固定 hub：审批与 cookie sink"
   ```

   默认取主机名作节点 id、监听 `0.0.0.0:7940`、自动生成网络 token 与自身 `node_key`、写入 `role = "hub"`、cookie 角色为 `sink`，并安装常驻服务（Linux systemd user / macOS LaunchAgent）。`--description` 是可选短说明（最多 200 字，不能换行），会随节点注册同步到 hub，后续用 `abx node describe "..."` 修改。hub 是一等 node：本机不需要再 `abx node hub add` 或第二套服务，直接使用 self-uplink（线协议 `source_node = <hub uid>`，`"hub"` 仍是管理/peer 目标别名；地址由 `[node].listen` 回环映射：`0.0.0.0`→`127.0.0.1`、`::`→`::1`）即可运行 `abw nodes` / `abw --cdp node://` / `abx connect --node`。旧版 hub 配置在 `abx hub` 启动或客户端命令加载时自动补齐 `role` 与 `node_key`，保留 token/peers/审批，不轮换 token、无需重新审批；升级后需重启一次新版 `abx hub`。若 `[node].listen` 绑定具体非回环 IP，客户端会明确报错，请改为 `0.0.0.0`、`::` 或回环地址。需要覆盖时看 `abx init --help`。完成标准：退出码 0；`abx status --json` 的 `node.role` 为 `hub`、`node.hasNetworkToken` 与 `node.hasNodeKey` 均为 `true`、`node.description` 为设置的说明；`abx node hub list` 显示自身 self-uplink。

3. 在其余每台机器本地初始化为 node（默认角色，不需要 `--hub`），再单独连接一个或多个 hub：

   ```bash
   abx init --as node --description "Mac 工作机：Figma / Slack / GitHub"
   abx node hub add <hub-host>[:<port>]            # 例如 10.66.0.5；省略端口默认 7940，可重复连接多个 hub（无需本地别名）
   ```

   默认 macOS node 为 cookie `source`（使用 abx 内置 Chrome Cookie 读取器，无需外部二进制），Linux node 为 `sink`（由 abx node 内置监听 `127.0.0.1:9998` 并装 `abx watch`）；Linux 也可显式 `abx init --as node --cookie-sync source` 作为 source（读取本机 Google Chrome 默认 profile；Linux v10/basic 用 `peanuts` 无需 keyring，v11 用 Secret Service，KDE KWallet 暂不支持）。`abx init` 自动生成 `node_key` 并安装服务。`--description` 建议写清这台机器的用途和登录了哪些站点，agent 会用它选择 Cookie source；省略时保留原说明。之后可用 `abx node describe "..."` 修改、`abx node describe` 查看、`abx node describe --clear` 清空，保存后会自动重启本机服务广播新说明。每添加一个 hub，`abx node hub add` 会自动发现并记录 hub 显示名与稳定 uid（同名多 hub 用 uid/地址消歧），并创建一个指向该 hub 自身的 peer（`send_cookie=false`、`allow_chrome=false`，可调整）；node 自动向各 hub 申请加入，无需手工复制 token 或 `shared_secret`。hub 需放行 TCP 7940（节点默认只监听回环，仍可经 hub 中继访问）。完成标准：退出码 0；`abx node hub list` 中 hub 地址、显示名与稳定 uid 正确，`abx status --json` 的 `node.hasNodeKey` 为 `true`，`node.description` 与预期说明一致。可用 `abx node rename <new-id>` / `abx hub rename <new-id>` 改显示名，不影响稳定 uid、密钥、审批与已绑定连接。

4. 在 hub 上审批新节点：

   ```bash
   abx hub pending
   abx hub approve <node-id>
   abx hub nodes
   ```

   完成标准：`abx hub nodes` 中所有目标节点为 `approved`；节点重连后 `abx status --json` 的 `node.hubs[].hasNetworkToken` 变为 `true`，这仅表示入网，不表示已授权共享登录态。hub 自身是 self-approved，不需要也不能通过 `abx hub approve hub` 重新审批。`abx hub pending` / `abx hub nodes` 会显示 `说明=...`，可据此确认节点用途；离线节点保留最后一次登记的说明。

   只在用户明确同意将登录态发给指定目标时开启 `send_cookie`；仅要求连接节点则保持关闭。管理目标权限（统一在一张 `[[node.peers]]` 表）：

   ```bash
   abx node peer list
   abx node peer set <peer-name> --send-cookie on  # 仅在确认后使用 list 中的实际名称；macOS source 首次开启时自动触发钥匙串授权
   abx node peer add <target-name> <hub-name>/<node-id> --send-cookie on   # 目标节点需 cookie_sync=sink 且经该 hub 接入
   abx node peer set <target-name> --send-cookie off --allow-chrome on    # 调整出站 cookie / 入站 Chrome 权限
   abx node peer on <target-name> | off <target-name> | remove <target-name>
   abx node chrome-access [all|allowlist]                                  # 本机 Chrome 入站策略（默认 all）
   ```

   在 macOS source 上，首次使某个 peer 生效为 `enabled && send_cookie`（`peer set/add --send-cookie on`，或 `peer on` 启用已设置 `send_cookie=true` 的 peer）时，若 `cookieSourceState` 缺失或为 `needs_authorization`，CLI 会在当前交互终端自动调用一次钥匙串授权向导（等价于 `abx cookie setup-keychain`），验证导出成功后才写入配置；用户取消/失败则保持配置不变并返回非零。非交互终端不会弹密码提示，会拒绝修改并提示先运行 `abx cookie setup-keychain`。Linux source 不会强制弹密码：首次开启后由后台导出；v11 keyring 未解锁时记录 `needs_authorization`，后台仍按事件/30 秒周期重试，解锁后自动恢复，也可运行 `abx cookie setup-keychain` 立即验证。

   完成标准：`abx node peer list` 中目标 `enabled=true` 且按需设置 `send_cookie`；`allow_chrome` 仅在目标节点 `chrome_access="allowlist"` 时限制入站 Chrome 来源；目标节点 `cookie_sync=sink`、已通过所属 hub 审批且源节点明确授权推送时，source 的 `abx-node` 会自动经节点网络推送快照（不创建任何外部 source/sink 服务或 `source.yaml`）。

5. 验证整网：

   ```bash
   abx doctor
   abx status --json
   ```

   完成标准：`abx doctor` 无 `fail`（无 systemd user bus 的容器/WSL 里 `service` 可能是 `warn`，按提示手工启用服务）；`abx hub nodes` 与各节点 token 状态一致。

## 使用已接通的链路

### 复用 Chrome 登录态

- **同机 Chrome 登录态**：直接使用 agent-browser 原生 `--profile <name|path>`（如 `abw --profile Default --session <name> open <url>`；`agent-browser profiles` 可查看 profile），或 `abw --cdp <port|url>` / `--auto-connect` 连接运行中的 Chrome。`abw` 不再导出本机 Chrome Cookie，也不会自动注入远端 Cookie；原生 `--profile` 非 `node:` 取值原样透传。`node:` 命名空间保留给远端节点选择器（`--state node:<uid>` / `--profile node:<uid>`），`@local` 或本机 `[node].id` 会被拒绝。
- **跨节点 source（显式选择）**：source 节点（macOS 默认；Linux 需显式 `--cookie-sync source`）的常驻 source watcher 在 `send_cookie=on` 授权后监听 Chrome Cookies 变化（启动立即推一次，500ms debounce，30 秒最小推送间隔 + 30 秒 baseline，watcher 失败降级 3 秒轮询），导出本机 Chrome Cookie 并经节点网络加密推送到 sink；sink 上 `abw` 必须显式用 `--state node:<source-uid>`（一次性 state 快照）或 `--profile node:<source-uid>`（自动创建并持久化的托管 Chrome profile，默认 `~/.local/share/abx/profiles/node/<uid>`，启动前 bootstrap 最新快照并随后台同步更新）选择某个 source。省略节点选择器时不注入任何远端 Cookie，也不再默认使用首个/默认 source；普通命令不写注册表。
- **sink 默认 source 就绪确认**：`abx status --json` 中 `sidecar.exists` 与 `state.exists` 为 `true`，必要时执行 `abx sync --force`。完成标准：`state.count` 大于 0。
- **钥匙串/系统 keyring 未授权**：若 `abx status --json` 的 `cookieSourceState.status` 为 `needs_authorization`（或 `abx doctor` 的 `cookie-source` 为 warn），macOS 表示后台 source worker 已暂停导出，不会再按事件/30 秒 baseline 反复触发系统授权弹窗；Linux 表示 v11 keyring 尚未解锁，后台仍会按事件/baseline 重试，解锁后自动恢复（不会弹密码）。macOS 不要靠重启服务刷弹窗：在交互终端重新执行一次 `abx node peer set <peer> --send-cookie on` 会自动触发授权，也可直接运行 `abx cookie setup-keychain`，按提示输入一次登录密码；Linux 先解锁桌面会话的系统 keyring（GNOME Keyring/libsecret；KDE KWallet 暂不支持），也可运行 `abx cookie setup-keychain`（无需密码）立即验证导出；成功后状态写回 `ok`，后台下一轮自动恢复导出与推送（`send_cookie=off` 时只恢复 source worker 的导出能力，不会向远端推送；同机 `abw` 不读取该导出）。Linux 的 v10/basic Cookie 不依赖 keyring。

1. 用 `abw` 执行浏览器动作：

   ```bash
   abw --session-scope worktree open https://example.com
   SESSION="$(abw session id --scope worktree --prefix abw-worktree)"  # 需要手动 inject 时对应自动生成的 session id
   ```
   加 `--session-scope worktree` 会按当前 git worktree 自动生成并注入独立 session（`abw-worktree-<hash>`；也支持 `cwd`/`git-root`，`off` 关闭；也可用环境变量 `ABX_SESSION_SCOPE=worktree` 设置默认作用域）；需要指定固定 session 时用 `--session <name>`。`--session-scope` 对 `--no-cookie-sync` / 外部 Chrome 目标同样生效，只是不做 Cookie 注入。

   `abw --state node:<source-uid>` 会先按 `ABX_COOKIE_MAX_AGE_SECS`（默认 120 秒，负数/非数字回落默认）判断本地快照是否过期；过期或缺失时通过 hub 让 source 立即补推一次，再用 `abx sync` 刷新该远端 source 快照 state，然后给新浏览器注入 `--state ~/.cache/abx/states/<source-uid>.json`；`abw --profile node:<source-uid>` 则自动创建 0700 的托管 profile 目录，实际传入 `--profile <路径>`，启动前静默用最新快照 `state load` bootstrap；`abx watch` 常驻监听全部 source sidecar 并按 session 的 `cookieSource` 精确增量注入。未指定节点选择器时不注入远端 Cookie、也不改写注册表；无需登录态时可省略节点选择器或加 `--no-cookie-sync`（该 session 记为 disabled，活跃时保留已有来源，之后再用 `--state`/`--profile node:<uid>` 即恢复）。快照刷新失败默认告警并继续启动（state 模式剥离 `--state`，profile 模式跳过 bootstrap），`--strict-cookie-sync` 退出 1；state 为 `0600`、profile 目录为 `0700`，错误输出不打印 Cookie 值。完成标准：页面动作成功且登录态生效（同机则使用原生 `--profile` / `--cdp`）。需要手动注入时用 `abx inject --session "$SESSION" --no-sync`（`$SESSION` 由上方 `abw session id ...` 取得）；批量前先 `abx inject --all-managed --dry-run` 预览目标。

   多个 source 推同一 sink 时，各 source 的快照独立保存在 `~/.agentcookie/sources/<source-uid>/cookies-plain.db`（source 以稳定 uid 上报）；首个成功推送的 source 仍记录为 `~/.agentcookie/sources/default`，但该指针只服务未指定 `--source` 的 `abx sync/watch/inject` 及旧 session，`abw` 不会自动使用。节点 Cookie 用 `node:` 命名空间显式选择：

   ```bash
   abw --state node:<source-uid> --session "$SESSION" open https://example.com   # 一次性 state 快照
   abw --profile node:<source-uid> --session "$SESSION" open https://example.com # 自动创建/更新的托管 profile
   abx sync --source <source-uid> --force
   abx watch                             # 默认监听并匹配全部 source
   abx watch --source <source-uid>       # 仅监听/匹配单个 source
   abx inject --all-managed --dry-run    # 默认扫描全部 source
   abx inject --all-managed --source <source-uid> --dry-run
   ```

   `node:` 前缀的 `--state` 由 `abw` 消费并替换为对应 state 路径，不创建持久 profile；`node:` 前缀的 `--profile` 消费后替换为托管 profile 绝对路径（`<data_dir>/profiles/node/<uid>`，默认 `~/.local/share/abx/profiles/node/<uid>`），启动前用最新 state 静默 bootstrap，运行中由 watcher 增量注入（远端同名 Cookie 覆盖本地，本地独有 Cookie 与非 Cookie 数据保留，远端删除不自动传播；活跃 session 只能复用同一 profile，其他活跃 session 不得占用同一 profile，冲突退出码 2；仍占用托管 profile 的活跃 session 也不能直接切到外部目标/原生 profile，需先 close）。`--state node:<uid>` 同样要求活跃 session 的来源可证明：换 source 或注册表没有来源记录（`--cdp`/原生 profile/旧版本启动）都退出码 2。原生 `--profile <name|path>` 原样透传给 agent-browser，与 `node:` 选择器互斥。旧 `--cookie-source` 与 `ABX_COOKIE_SOURCE` 已移除（退出码 2 并提示迁移）；`default`、`@local` 与本机 `[node].id` 不可作为节点 source。显式选择器始终使用 `~/.cache/abx/states/<source-uid>.json` 并记录 `cookieSource=<source-uid>`（profile 模式另记 `profile`）。查看 sink 上可用 source（`SOURCE_UID` 列）与 `ABX_DEFAULT`（只影响 `abx` 侧，abw 从不隐式使用）；选择前先跑 `abw nodes`：`DESCRIPTION` 列是各节点自述用途，`COOKIE` 列显示节点是否有快照，结合两者再决定用哪个 `node:<uid>`（离线/未授权节点需加 `--all`）：

   ```bash
   abw nodes
   abw nodes --all
   abw nodes --json
   abw cookie-sources
   abw cookie-sources --json
   ```

### 驱动另一台节点的 Chrome

1. 在目标节点的 Chrome 打开 `chrome://inspect/#remote-debugging` 并开启「Allow remote debugging」；Chrome 144+ 会只写用户数据目录的 `DevToolsActivePort`（不再提供 `/json/version`），abx 会自动读取其中的浏览器级 WebSocket 路径（`abw nodes --json` 可看 `chromeWsPath`；自定义 Chrome 用户数据目录设置 `ABX_CHROME_USER_DATA_DIR`）。确认目标节点已 approved（普通节点在 `abx status --json` 中看对应的 `node.hubs[].hasNetworkToken`）。若目标节点把 `chrome_access` 设为 `allowlist`，需在目标节点添加来源 peer 并开启 `allow_chrome`（普通 node 示例 `abx node peer add <source-node> <hub>/<source-node> --allow-chrome on --send-cookie off`；允许 hub 本机访问时使用 `node_id = "hub"`、`node_uid = <hub uid>`、`allow_chrome = true` 的 peer（`hub` 为 hub uid））；目标节点的现有 peer 不需要因 hub 升级而改动。完成标准：目标节点 token 就绪且 Chrome 调试端口可用。
2. 在任意已接入节点（包括 hub 本机）查看可连接节点并执行：

   ```bash
   abw nodes                        # 默认只看 online 且 allowed；--all 显示离线/被拒绝原因；--json 输出详情
   abw --cdp node://<node-id> --session "$SESSION" open https://example.com
   abw --cdp node://<node-id> --session "$SESSION" snapshot -i   # 复用同一常驻转发器/端口/CDP 端点
   abw --session "$SESSION" close                          # 关闭 session 并停止对应转发器（close --all 清理全部）
   ```

   `abw --cdp node://` 需要本机 `[node].id` 与 `[node].node_key` 用于向 hub 证明来源身份（普通 node 按 hub 名派生；hub 本机使用 `source_node = <hub uid>` 与 self-uplink 派生密钥，服务端校验非空摘要且仅接受 hub 本机 uid/回环来源）；若目标为 allowlist，会自动经 hub `Authorize` 获取目标签发的一次性 grant（30s，绑定来源与密钥摘要）再直连/中继。hub 本机无需额外配置/服务，也不要把目标节点改成 `chrome_access = "all"` 绕过。它为当前 session 维护一个仅监听 `127.0.0.1` 的常驻本地转发器：首次命令启动后，同一 session 访问同一目标的后续命令复用同一本地端口与 CDP 端点，`abw --session <id> close` / `close --all` 或空闲 TTL（默认 1 小时，`ABX_FORWARD_IDLE_SECS` 可调，0 禁用）后停止；若目标节点返回 `DevToolsActivePort` 中的路径则展开为 `--cdp ws://127.0.0.1:<本地端口><path>`，否则回退 `--cdp <本地端口>`；`abw` 不自动加 `--pin-tab`，需要固定 tab 时自行追加。Chrome 144+ 的远程调试授权按新的浏览器级 CDP 连接确认：同一 session 首次建立连接一般只弹一次确认，但新 session、`close` 后重开、转发器或 agent-browser daemon 重建时会再次弹窗，需要在目标机器点击「允许」；abw 不会自动点击或绕过。它属于外部 Chrome 目标：不导出/不注入 cookie state，也不新起浏览器（本机运行中的 Chrome 直接用原生 `--cdp <port|url>` 或 `--auto-connect`）；外部目标 `--cdp`（含 `node://`）/`--auto-connect` 最多一种且不能与 Cookie 参数/显式 `--state` 同时使用；`--pin-tab`/`--no-pin-tab` 原样透传，不参与冲突校验。端口缺省为 `[remote].port` / 9222，其他端口需在目标节点 `[node].allowed_ports` 与 hub 白名单放行。排障可先用 `abx connect --node <node-id> --local 127.0.0.1:9223 --once` 验证隧道。完成标准：页面在目标节点 Chrome 中打开。`--cdp node://` session 属于 external，不参与 cookie 增量注入。

## 诊断

先运行 `abx doctor` 与 `abx status --json`，按报告中的 `fail` / `warn` 修复；具体选项以 `abx <command> --help` 为准。

- 节点一直 pending：hub 上执行 `abx hub pending`、`abx hub approve <node-id>`；检查 hub 的 7940 可达与 hub 服务状态；节点再看对应的 `node.hubs[].hasNetworkToken`。完成标准：`abx hub nodes` 为 `approved` 且节点 token 为 `true`。
- 登录态没同步：核对 source 与 sink 的 `abx-node`（或 hub 的 `abx-hub`）与 sink 的 `abx-watch` 服务状态，确认 source 节点为 macOS 或 Linux（Linux 需显式 `--cookie-sync source`）、`abx doctor` 的 `chrome-cookies` 检查通过；用 `abx status --json` 查看 `cookieSourceState`、`defaultCookieSource`、`cookieSources`、`node.peers`、`node.description` 与 `node.chromeAccess`，用 `abx node hub list` / `abx node peer list` 确认 hub token 已就绪、对端已启用且 `send_cookie=on`；用 `abw nodes` 查看节点说明（`DESCRIPTION`）与快照（`COOKIE`），用 `abw cookie-sources` 查看 sink 上可用 source 与默认 source，并确认启动 session 时显式传入 `abw --state node:<source-uid>` 或 `abw --profile node:<source-uid>`（省略不会注入）；说明不对时在对应节点执行 `abx node describe "..."`；用 `abx cookie pull --node <uid|显示名>` 主动补拉，用 `abx sync --force` 重建默认 state，用 `abx sync --source <source-uid> --force` 重建指定 source state，用 `abx inject --all-managed --dry-run` 查看目标 session（检查 `source-unavailable` / `other-source`）。完成标准：`~/.agentcookie/sources/<source-uid>/cookies-plain.db` 更新、state 有 cookie、managed session 注入成功。
- 钥匙串/系统 keyring 授权/弹窗循环：`cookieSourceState.status=needs_authorization` 或 `abx doctor` 的 `cookie-source` warn；macOS 表示 source 已暂停导出、后台不会自动重试，Linux 表示 v11 keyring 未解锁但后台仍会自动重试。macOS 在交互终端重新执行 `abx node peer set <peer> --send-cookie on` 会自动触发一次授权，也可直接运行 `abx cookie setup-keychain`（提示输入一次登录密码，为 Chrome Safe Storage 设置 apple-tool partition，再验证内置读取器导出并写回 `ok`）；Linux 先解锁桌面会话的 Secret Service（GNOME Keyring/libsecret；KDE KWallet 暂不支持），也可运行 `abx cookie setup-keychain`（无需输入登录密码；v10/basic 不依赖 keyring）立即验证。非交互终端（macOS）不会自动触发，会提示先手工运行 `abx cookie setup-keychain`。不要把登录密码写入脚本/日志/聊天。若弹窗卡住，先关闭残留弹窗并检查残留 `security` 进程后重试。
- 本机 Chrome 登录态没进受管浏览器：确认使用 agent-browser 原生 `--profile <name|path>`（如 `abw --profile Default --session <name> open <url>`；不要误写成 `--profile node:<source-uid>`，后者是托管远端 profile），用 `agent-browser profiles` 查看可用 profile；`--cdp`/`--auto-connect` 连接已有 Chrome，不注入 Cookie，不能用它验证新浏览器登录态。跨节点快照缺失则检查 source worker、`abx doctor` / `abx status --json` 与 `abw cookie-sources`。
- 远程 Chrome 不通：先用 `abw nodes --all` 查看目标节点的在线/允许/Chrome 监听状态与原因；确认目标节点已 approved、`abx node` 在运行、Chrome 已开启 remote debugging、端口在 `allowed_ports`；若 `abw nodes --json` 缺少 `chromeWsPath`，检查目标 Chrome 的调试端口是否与配置 `remote.port` 一致，以及自定义用户数据目录是否设置 `ABX_CHROME_USER_DATA_DIR`；若目标 Chrome 弹出远程调试授权框请点击「允许」（同一 `--session` 后续 `--cdp node://` 命令应复用常驻转发器与固定端点，若每条命令都弹窗先确认两端已升级、未被 `ABX_FORWARD_IDLE_SECS` 过早回收且 agent-browser daemon 未重启，必要时 `abw --session <id> close` 后重建）。若目标 `chrome_access="allowlist"` 确认目标 peer 中该来源 `enabled && allow_chrome` 且 `hub`（hub uid）/`node_uid` 匹配（hub 本机来源为 `node_id = "hub"`、`node_uid = <hub uid>`）；若身份校验失败确认本机 `[node].id`/`node_key` 完整，hub 本机确认 `abx status --json` 中 `node.role = "hub"` 且 `node.hasNodeKey = true`，并确认双方已升级且 `abx hub` 已重启（旧 hub 无 `node_key` 会拒绝 hub 来源）；若 hub 监听具体非回环 IP，按报错修正 listen；用 `abx connect` 验证隧道。完成标准：`abw --cdp node://` 能打开页面。
- 升级后若提示缺少 `req_id` 或协议版本不兼容：核对两端 hub/node 启动日志的版本，确认维护窗口后重启仍在运行的旧服务。不要通过重复审批或放宽校验来修复版本不一致。旧 hub 升级后首次启动会自动补 `role = "hub"` 与 `node_key`（保留原有 token、peers、审批，不轮换 token）；新版 CLI 与旧 hub 进程混用时 hub 来源会被拒，需同时升级并重启 `abx hub`。
- 服务异常：Linux 查 `systemctl --user status <unit>` 与 `journalctl --user -u <unit>`；macOS 查 `launchctl print gui/$(id -u)/<label>`；日志在 `~/.abx/`。macOS `launchctl bootstrap` 失败时，按 `abx init` 输出给出的手工命令重试。完成标准：相关服务 active / running，`abx doctor` 无 `fail`。

## 边界

- 节点控制与数据连接为明文 TCP，仅用于可信局域网或 WireGuard / Tailscale / SSH 隧道；不要把 7940 暴露到公网。信任模型为“审批即信任”（ADR 0017 + 0018 + 0019）：cookie 是否外泄由源节点 `send_cookie` 出站控制（sink 不做来源白名单）；Chrome 入站由目标节点 `chrome_access` + `allow_chrome` 控制，allowlist 下由 hub 校验来源 `node_key` 身份并签发一次性 grant；hub 本机也是完整 node（`role = "hub"` + `node_key`），hub 自身线协议 `source_node = <hub uid>` 仍强制仅来自 hub 回环并校验非空派生密钥摘要；不要将 hub 共享给互不信任的节点，也不要通过 `chrome_access = "all"` 绕过 allowlist。
- cookie 同步只复制 cookie，不包含 localStorage / IndexedDB / 缓存；DBSC 站点（如 Google）无法仅靠复制 cookie 获得登录态。`--state node:` 只在启动时加载快照；`--profile node:` 的托管 profile 会保留本地独有 Cookie 与非 Cookie 数据，启动前 bootstrap 并由 watcher 增量合并最新快照（远端删除不自动传播）。同机 Chrome 登录态使用 agent-browser 原生 `--profile`（只读 profile 快照，不持续同步 Chrome 后续变化）或 `--cdp`/`--auto-connect`。
- hub 与 Linux node 默认 cookie sink，macOS node 默认 source；Linux 需要作为 source 时必须显式 `abx init --as node --cookie-sync source`；`--cookie-sync` 只在需要改变默认角色时使用。source 节点通过 `abx node peer set ... --send-cookie on|off` 决定同步到哪些目标节点（新加 hub 默认关闭，已有 peer 不变，旧 `abx node cookie` 已移除）；目标节点需为 `cookie_sync = "sink"`（hub 或 Linux node）且与 source 经同一 hub 接入。快照由 abx 用节点网络 token 在应用层加密并认证，sink 接受自身配置的所有 hub token；不存在 `shared_secret`、`source.yaml` 或 `sink.yaml`。不同 node 的稳定 uid 不同，显示名重复不会共用 source 目录；默认 `abx watch` 与 `abx inject --all-managed` 会扫描全部 source 并按每条 session 的 `cookieSource` 精确注入，`--source <source-uid>` 仅用于只监听/只注入单个 source。
- 每台机器的 `abx init` 必须在本机执行；abx 没有远程初始化另一台机器的命令。`abx init` 不安装或复制 `abw`（`abx` 与 `abw` 由同一个 npm 包提供，交给安装渠道统一管理 PATH），只把改版 agent-browser skill 覆盖安装到 `~/.agents/skills/agent-browser/SKILL.md`；`abx` 自身 skill 只通过 `abx skill show` 读取，不安装到全局。

<!-- managed by abx -->
