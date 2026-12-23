# ADR 0025：`abw` 用 `--profile node:<source-uid>` 显式选择远端 Cookie，取消隐式默认 source

- 状态：已接受
- 日期：2026-12-23

## 背景

`abw` 原先把跨节点 Cookie 选择实现为专用选项 `--cookie-source <source-uid>`（及环境变量
`ABX_COOKIE_SOURCE`），并且省略时在 `sink` 角色上自动使用首个成功推送的 source（记录在
`~/.agentcookie/sources/default`）。这带来两个问题：

- `agent-browser` 原生已用 `--profile <name|path>` 选择本机 Chrome profile（只读快照），`abw`
  另造 `--cookie-source` 与原生参数语义割裂；用户期望“选一个 profile”的直觉同样能指定某个节点的
  Cookie 快照；
- 省略参数时自动落回首个成功推送的 source，隐式改变了 session 的登录态来源，用户难以从命令本身
  看出实际注入了哪个节点的 Cookie。

## 决策

- **命名空间参数**：`abw` 保留 `--profile` 的原生命名；仅当取值为 `node:<source-uid>`（含
  `--profile=node:<source-uid>`）时由 `abw` 消费，表示选择 sink 上该远端 source 的 Cookie 快照，
  刷新并注入对应 `--state`，不向 `agent-browser` 透传 `--profile`。其他 `--profile <name|path>`
  原样透传给 `agent-browser`，不触发远端 Cookie 注入。
- **取消 abw 的隐式默认 source**：省略 `--profile node:<source-uid>` 时不读取/刷新/注入任何远端
  Cookie，session 记为 managed + `cookieSync=false`（disabled），与角色无关；`sink` 不再自动采用
  默认 source，source/off 也不注入。
- **移除旧接口**：删除 `--cookie-source` 与 `ABX_COOKIE_SOURCE`；正常命令使用旧选项/环境变量时退出
  码 2 并提示迁移到 `--profile node:<source-uid>`（信息命令、外部目标、显式 `--state` 等本就跳过
  Cookie 选择的路径不受环境变量影响）。`node:default`、`node:@local` 与本机 `[node].id` 均被拒绝
  （退出码 2）；`--profile node:<source-uid>` 与原生 `--profile`、`--no-cookie-sync`、显式
  `--state`、`AGENT_BROWSER_STATE`、外部目标（`--remote`/`--node`/`--cdp`/`--auto-connect`）互斥
  （退出码 2）。显式节点 profile 仍优先于 `ABX_NO_COOKIE_SYNC=1`。
- **保留跨节点同步链路与默认指针的 CLI 作用**：source 节点的后台导出/推送、sink sidecar 写入、
  `abx sync/watch/inject --source` 全部保留；`~/.agentcookie/sources/default` 仍由首个成功推送的
  source 记录，但仅用于未指定 `--source` 的 `abx sync` / `abx watch` / `abx inject`（以及默认
  watcher 对 `cookieSource` 未记录的 session 匹配），`abw` 永远不隐式使用它。显式选择默认 source
  时 state 沿用 `~/.cache/abx/state.json`，注册表不记 `cookieSource`；选择其他 source 时 state 为
  `~/.cache/abx/states/<source-uid>.json` 且记录 `cookieSource=<source-uid>`。

## 影响

- 命令更明确：跨节点登录态必须写出 `abw --profile node:<source-uid> ...`；本机登录态继续用
  `abw --profile <name|path> ...`，两者在同一参数下通过命名空间区分。
- `node:` 成为保留的 profile 名称前缀；若本机 profile 名或路径恰好以 `node:` 开头，将无法通过
  `--profile` 透传（可通过路径写法规避或使用 `--remote`）。
- 旧脚本若依赖 `--cookie-source` / `ABX_COOKIE_SOURCE` 或省略参数自动注入，会收到明确报错（前者）
  或不再注入 Cookie（后者），需要显式加上 `--profile node:<source-uid>`。
- 内置 skill、README、PRD、DESIGN 与 CLI `--help` 同步更新为该契约。
