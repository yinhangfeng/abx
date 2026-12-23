# ADR 0024：移除 `abw` 本机 Chrome Cookie 导出与注入

- 状态：已接受（参数/默认行为部分由 [0025](0025-abw-profile-node-namespace.md) 修订）
- 日期：2026-12-23
- 后续变更：`abw` 的 `--node` 入口已改为 `--cdp node://...`，`--remote` 已移除；详见 [ADR 0026](0026-abw-cdp-node-scheme.md)。

> 注：本 ADR 记录移除本机 Chrome Cookie 导出注入本身；其中 `--cookie-source` / `ABX_COOKIE_SOURCE`
> 与 sink 默认 source 注入的描述已由 ADR 0025 取代（改为 `--state node:<source-uid>` / `--profile node:<source-uid>` 且省略不注入）。

## 背景

`abw` 曾支持在 source 角色默认（或任意角色显式 `--cookie-source @local` / 本机 `[node].id`）时调用本机
`agentcookie export` 生成 storageState 并注入 `--state`，用于“同机独立 session 复用本机 Chrome 登录态”。
但 agent-browser 0.45+ 已原生支持：

- `--profile <name|path>`：把本机 Chrome profile 复制为临时只读快照，独立 session 可直接复用登录态，且不影响原 profile；
- `--remote` / `--auto-connect` / `--cdp`：连接运行中的 Chrome。

因此同机路径与原生能力重叠，还额外引入了 `abw` 读取 Chrome、Keychain 授权面、`states/@local.json` 及
`cookieSource="@local"` 等特殊语义。跨节点场景则仍需 abx 推送快照：`--profile` 不能跨机器，直接远程驱动
Chrome 需要浏览器运行与远程调试授权，和“新起独立浏览器带登录态”是不同需求。

## 决策

- 移除 `abw` 的**本机** Chrome Cookie 导出/注入路径：
  - 删除 `CookieSource::Local` / `@local` 与本机 `[node].id` 作为 Cookie 来源的语义；
  - 删除 `cookie_sync::local_state_path`、`local_sync_options`、`refresh_local_state` 及 `sync::write_state_rows`；
  - `abw` 不再调用 `agentcookie export` 读取本机 Chrome，不再创建 `~/.cache/abx/states/@local.json` 或在注册表记录 `cookieSource="@local"`。
- `--cookie-source <source-uid>`（及 `ABX_COOKIE_SOURCE`）只表示 sink 上远端 source 快照；显式传入 `@local` 或本机 `[node].id` 退出码 2，并提示改用 agent-browser 原生 `--profile` 或 `--remote`/`--auto-connect`。
- 按角色的默认行为：`sink` 仍默认同步默认 source 快照并注入 `--state`；`source` / `off` 默认不注入（session 记为 `disabled`）。
- 保留跨节点同步全部链路：source 节点 `agentcookie export`、`exported_cookie_row` / `write_source_sidecar`、节点网络加密推送、sink sidecar/sync/watch/inject，以及 `abw --node` / `--remote` 外部 Chrome 目标。
- 保留 `--no-cookie-sync` 与 `--strict-cookie-sync`：前者用于禁用快照刷新/注入（sink 上使用原生 `--profile` 时配合使用），后者用于跨节点快照刷新失败时退出 1。
- 同机登录态推荐写法：
  - 独立 session + 本机 Chrome profile：`abw --profile Default --session <name> open <url>`（sink 上加 `--no-cookie-sync`）；
  - 连接运行中的 Chrome：`abw --remote open <url>` / `abw --auto-connect ...`。

## 影响

- `abw` 的职责收窄为：跨节点 source 快照注入、会话隔离与注册、外部 Chrome 连接；同机登录态交给 agent-browser 原生能力。
- source 节点仍保留 agentcookie 与 Keychain 授权，因为后台 source worker 仍需读取本机 Chrome 并推送到远端 sink；`send_cookie=off` 仍是出站边界。
- 旧版本生成的 `~/.cache/abx/states/@local.json` 不再被读取或写入，属于缓存文件，无需迁移；用户显式 `--cookie-source @local` 或 `ABX_COOKIE_SOURCE=@local` 会得到迁移提示。
