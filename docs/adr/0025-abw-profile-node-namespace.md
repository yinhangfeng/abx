# ADR 0025：`abw` 用 `node:<source-uid>` 命名空间区分远端 state 快照与托管 profile，取消隐式默认 source

- 状态：已接受
- 日期：2026-12-23
- 后续变更：其中外部目标与 `--pin-tab` 相关描述由 [ADR 0026](0026-abw-cdp-node-scheme.md) 修订：`--remote` / `--node` 已移除，`--pin-tab` 由使用者决定。

## 背景

`abw` 原先把跨节点 Cookie 选择实现为专用选项 `--cookie-source <source-uid>`（及环境变量
`ABX_COOKIE_SOURCE`），并且省略时在 `sink` 角色上自动使用首个成功推送的 source（记录在
`~/.agentcookie/sources/default`）。遗留问题有三类：

- `agent-browser` 原生已用 `--profile <name|path>` 选择本机 Chrome profile，`abw` 另造
  `--cookie-source` 与原生参数语义割裂；用户期望“选一个 profile”的直觉同样能指定某个节点的
  Cookie 快照；
- 省略参数时自动落回首个成功推送的 source，隐式改变 session 登录态来源，命令本身看不出实际注入
  了哪个节点；
- 只用一次性 `--state` 时无法承载本地新增的 Cookie / localStorage / IndexedDB，而把 `node:` 固定
  映射成一次性 `--state` 又会丢失多 source 下每个 session 精确归属与持久 profile 能力。

## 决策

- **统一使用 `node:<source-uid>` 命名空间，参数决定语义**：
  - `--state node:<source-uid>`（含 `--state=node:<source-uid>`）：一次性远端 Cookie 快照语义。
    `abw` 刷新该 source 的 state 后替换为原生 `--state <cache>/states/<source-uid>.json`，不创建
    持久 profile，不把 `node:` 透传给 `agent-browser`。显式 node 选择器始终以稳定 uid 作为
    registry source key 与 state 路径（即使该 uid 恰好是当前默认 source），避免默认指针切换后
    跨 source 注入。
  - `--profile node:<source-uid>`（含等号写法）：真正的托管持久 Chrome profile。目录为
    `<data_dir>/profiles/node/<source-uid>`（默认 `~/.local/share/abx/profiles/node/<uid>`，
    `ABX_DATA_DIR` 可覆盖），首次使用自动创建并设为 `0700`；拒绝符号链接与非目录。实际向
    `agent-browser` 传 `--profile <绝对路径>`，而不是 `--state`。启动前用最新 state 快照执行一次
    静默 `state load` bootstrap（保留用户命令前后出现的全局 launch flags，复用同一 profile/session 以免
    触发 relaunch），运行中由 `abx watch` 通过 CDP 注入更新。`state load` 按键合并：远端同名
    Cookie 覆盖本地，本地独有的 Cookie 与非 Cookie 数据保留；远端删除不自动传播。
  - 两者互斥；省略二者时不读取/刷新/注入任何远端 Cookie，与角色无关；普通命令不写注册表
    （只有该 session 已有托管归属且确认已不活跃时才清理），`sink` 不再自动采用默认 source。
  - 原生 `--profile <name|path>` 原样透传给 `agent-browser`，不触发远端 Cookie 注入。
- **显式节点选择器与默认指针解耦**：`abx sync/inject --source`、`abx watch` 的显式 source 路径仍
  为 `<cache>/states/<source-uid>.json`；省略 source 时默认 source 的兼容路径仍为
  `<cache>/state.json`。`abw` 显式 `--state node:` / `--profile node:` 的 registry 均记录
  `cookieSource=<source-uid>`；profile 模式额外记录 `profile="node:<source-uid>"`。默认 source
  指针只服务未指定 `--source` 的 `abx sync/watch/inject` 以及未记录 `cookieSource` 的旧 session。
- **默认 watcher / 批量注入支持多 source**：省略 `--source` 的 `abx watch` 与
  `abx inject --all-managed` 扫描默认/旧（`None`）分组和全部已发现的 source uid 分组，按每条
  managed session 的 `cookieSource` 精确匹配注入。已知但本次加载失败的 source 记
  `source-unavailable`，未知来源记 `other-source`；`--source <uid>` 仍保持单 source 模式。
- **移除旧接口**：删除 `--cookie-source` 与 `ABX_COOKIE_SOURCE`；正常命令使用旧选项/环境变量时退出
  码 2 并提示迁移到 `--state node:<source-uid>` 或 `--profile node:<source-uid>`（信息命令、
  外部目标、显式 `--state` 等跳过 Cookie 选择的路径不受环境变量影响）。`node:default`、`node:@local`
  与本机 `[node].id` 均被拒绝（退出码 2）。`--state/--profile node:<uid>` 与原生 `--state` /
  `--profile`、`AGENT_BROWSER_STATE`、`--no-cookie-sync`、外部目标（`--remote`/`--node`/`--cdp`/
  `--auto-connect`）互斥（退出码 2）。`ABX_NO_COOKIE_SYNC` 同时移除：设置后仅提示一次，不再影响
  行为（未指定选择器时本来就不注入）。
- **失败与占用策略**：
  - `--state node:<uid>` 无快照直接退出 1；刷新失败非 strict 告警并剥离 `--state` 继续，strict
    退出 1。
  - `--profile node:<uid>` 无快照或刷新失败非 strict 告警后用本地/空 profile 继续；strict 退出 1。
    bootstrap 失败非 strict 告警后继续执行原命令，strict 退出 1。
  - profile 归属校验在启动前进行：同一活跃 session 必须使用同一 profile（复用时不重复 bootstrap
    或注入），不同 profile、`--state` 接管或另一个活跃 session 占用同一 profile 均拒绝（退出码 2）；
    活跃 profile session 的后续普通命令不会清除注册表中的 profile 归属与 `cookieSync` 元数据。
  - **归属校验 fail-closed**：`profile` 模式下若 `agent-browser session list` 失败或注册表不可读，
    无法证明该 profile 未被其他进程占用，直接中止（退出码 2）并提示改用 `--state node:<source-uid>`；
    `--state` 模式仅在“注册表记录的来源与本次不同”时拒绝（无法证明该 session 没在用另一个 source），
    同来源时打印“页面可能被重置”告警后继续。原因是 Chrome 对同一 `user-data-dir` 的并发启动会直接
    失败（`SingletonLock`），并可能损坏 profile 状态。
  - **缺省 session 同样纳管**：`--profile node:<uid>` 未显式给出 `--session`/`ABX_SESSION_SCOPE`
    时，实际挂载的是 agent-browser 的 `default` session，注册表按该名字记录 `profile` 与
    `cookieSource`，使占用校验与 `abx watch` 增量注入同样生效（此前这类命令不写注册表）。
  - **显式关闭同步优先**：活跃 profile session 上执行 `--no-cookie-sync` 时保留 `profile`/
    `cookieSource` 归属，但把 `cookieSync` 置为 `false`，避免 watcher 继续向用户明确关闭同步的
    session 注入。

## 影响

- 命令更明确：一次性跨节点快照写 `abw --state node:<source-uid> ...`；需要持久 profile / 本地数据
  累积时写 `abw --profile node:<source-uid> ...`；本机登录态继续用
  `abw --profile <name|path> ...` 或 `--remote`/`--auto-connect`。
- `node:` 成为保留的 profile/state 取值前缀；若本机 profile 名或路径恰好以 `node:` 开头，将无法通过
  `--profile` 透传（可通过路径写法规避或使用 `--remote`）。
- 旧脚本若依赖 `--cookie-source` / `ABX_COOKIE_SOURCE` 或省略参数自动注入，会收到明确报错（前者）
  或不再注入 Cookie（后者），需要显式选择 `--state node:<source-uid>` 或
  `--profile node:<source-uid>`。
- **`--profile node:<uid>` 的语义在本次变更中发生了迁移**：alpha 版本里它是「刷新快照并注入一次性
  `--state`」，现在则切换为持久托管 profile（本地独有 Cookie 与非 Cookie 数据会保留、远端删除不
  自动传播）。需要旧的一次性快照语义请改用 `--state node:<source-uid>`；该迁移不会报错，属于需要在
  发布说明中显式提示的行为变化。
- 升级前的旧 session 注册项没有 `cookieSource`（当时等价于默认 source）；显式
  `abx watch --source <当前默认 uid>` / `abx inject --all-managed --source <当前默认 uid>` 会把它们
  视为归属该 source（它们确实消费 `<cache>/state.json`），不会误判为 `other-source`。
- 内置 skill、README、PRD、DESIGN、DEV_PLAN 与 CLI `--help` 同步更新为该契约。

## 补充（alpha.19）：注册表写入改由 Cookie 意图驱动

alpha.18 及之前的实现以“argv 里有没有 `--session`”决定是否写注册表，并把“没选来源”也写成
`cookieSync=false`，导致两类不自洽：活跃 session 的后续普通命令会清掉 `--state`/`--profile node:`
建立的归属（设置了 `ABX_SESSION_SCOPE` 的用户每条命令都会触发），`--no-cookie-sync` 也无法通过
再次选择来源恢复。本版把写入规则收敛为内部 `CookieIntent`：

- `Select`（显式 `--state`/`--profile node:`）：总是 `managed` + `true` + `cookieSource`，profile
  模式另记 `profile`；因此 `--no-cookie-sync` 可逆。
- `Disable`（显式 `--no-cookie-sync`）：`false`，但 session 活跃或活跃状态未知时保留已有
  `cookieSource`/`profile`；确定不活跃时清空。
- `Detach`（原生 `--profile`/`--state`、`--remote`/`--node`/`--cdp`/`--auto-connect`）：清空归属，
  分别记 `managed/false` 或 `external`。
- `None`（普通命令）：不写；仅当已有条目且确认不活跃时清理归属。

注册表 key 一律为实际挂载的 session（显式 `--session` / `AGENT_BROWSER_SESSION` / scope 派生 /
`default`），因此 `--state node:<uid>` 未传 `--session` 时也会记录 `default`。活跃 session 切换
`cookieSource` 拒绝（退出码 2），避免注册表与实际浏览器来源分叉。

同批修正：`abw nodes` / `abw cookie-sources` 的 `--json` 错误也输出 envelope，`cookie-sources`
把“没有 source”与“读不到目录”区分开（后者退出 1）；`abw nodes` 新增 `COOKIE` 列 /
`cookieUpdatedAt`；`--strict-cookie-sync` 无选择器时提示已忽略；无参数时只打印短用法。

## 补充（alpha.20）：收紧活跃 session 的来源与 profile 切换校验

alpha.19 的换源拒绝只在注册表记录了 `cookieSource` 时生效：活跃 session 若由 `--remote`、
原生 `--profile` 或旧版本启动（条目无来源，甚至没有条目），`--state node:<uid>` 会被静默
接受并把注册表改写成 `managed/true/<uid>`，随后 `abx watch` 按新来源续注，正好造成跨来源
混用。本版补齐两点：

- **来源必须可证明**：活跃 session 上 `--state node:<uid>` 只在注册表 `cookieSource` 等于
  本次 uid 时继续（剥离重复 `--state`）。换 source，或注册表没有来源记录，一律退出 2，
  提示先 `close` 或使用新的 `--session`。`--remote` 建立的 external 条目不能靠 `--state`
  被“认领”为托管；`--no-cookie-sync` 也不再抹掉仍活跃的外部目标的 `external` 标签。
- **profile 占用不能提前释放**：仍占用托管 profile 的活跃 session 切换到外部目标或原生
  `--profile` 时退出 2（先 `close`）。此前 `Detach` 会在启动前清空 `profile` 记录，若旧
  Chrome 仍在运行，另一个 session 可能并发启动同一 user-data-dir 并损坏 profile。

`session list` 探测失败的降级保持 alpha.19 行为：profile 模式 fail-closed；state 模式告警后
继续（无法判断活跃性时不做额外拒绝），文档已明确这一点。
