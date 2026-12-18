# 0003. M2：CDP 注入、session 注册表、`abx inject` 与 `abx watch`

- 状态：已接受
- 日期：2026-12-19
- 相关：`docs/PRD.md`（F1 / F2 / F3）、`docs/DEV_PLAN.md`（M2）、`crates/abx-core/src/{registry,cdp}.rs`、`crates/abx/src/{registry,agent_browser,cdp,inject,watch}.rs`

## 背景

M2 需要把 storageState 里的 cookie 注入远端浏览器级 CDP，并基于 session 注册表让 `abx watch` 只给活跃的 managed session 增量注入。这里记录实施中定下的契约。

## 决策

1. **注册表**：`~/.cache/abx/sessions.json`，`{ "version": 1, "sessions": { "<name>": { "cookieSync": bool, "kind": "managed"|"external", "updatedAt": unix_secs } } }`。`abx-core::Registry` 用 `BTreeMap` 保证稳定输出；`parse` 缺字段容错；`RegistryStore::load` 对损坏文件改名 `*.bak.<ts>` 后返回空表；`save` 走 `write_atomic`（0600）。
2. **CDP 参数映射**：`StateCookie` → `CdpCookieParam` 在 `abx-core::cdp`。`__Host-` 强制 secure、path `/`、不带 domain；仅 `domain` 带前导点时写 `domain`（否则 host-only）；`url = {https|http}://{host}{path}`；session cookie 或 `expires<=0` 不写 `expires`；`SameSite=None` 非 Secure 降级 `Lax`。序列化 camelCase 并省略 `None` 字段。
3. **注入传输**：`tokio-tungstenite` 连接浏览器级 WS，顺序发 `Storage.setCookies`，每 500 条分块，每块等待匹配 `id` 的响应（忽略事件消息、回应 Ping），连接/发送/等待共享单块 15s 超时；CDP `error` 记入 `InjectionReport.errors` 不中断后续块；空列表不连接。`http://host:port` 端点先用 tokio `TcpStream` 手写 GET `/json/version`（不引入 reqwest/ureq），取 `webSocketDebuggerUrl`。
4. **可测试抽象**：`CookieInjector` 用 `Pin<Box<dyn Future + Send>>` 返回 future（避免 `async_trait` 依赖）；`SessionQuerier` 抽象 `list_sessions` / `cdp_url`。`watch::tick` 只依赖这两个 trait，单元测试用假实现覆盖多 session/失败隔离/dry-run/清理。
5. **`abx inject` 语义**：`--session` / `--cdp` / `--all-managed` 三选一（clap 互斥 + 运行时校验，缺省退出码 2）；`--cdp` 无需 agent-browser；`--session` 不要求已注册；`--all-managed` 清理不活跃注册项并记录活跃但未注册的 session 为 `skipped(unregistered)`；`--json` 输出 `{ok, data:{injected, skipped, errors}}`，`ok = errors.is_empty()`，有错误即退出码 1。
6. **`abx watch` 语义**：首轮无条件 tick，之后只在 sidecar mtime 变化时 tick（间隔默认 `[watch].interval_ms` 或 5000ms，最小 500ms）；单 session 失败记入 `errors` 继续；`--dry-run` 返回 `wouldInject` + `skipped`（`disabled` / `external` / `unregistered`）且不注入、不保存注册表；`--json` 每轮一行 `{ok, data:{...}}`；SIGINT 退出。
7. **agent-browser 调用**：`AgentBrowser::resolve` 顺序 `ABX_AGENT_BROWSER` / 配置 `agent_browser_path` → `PATH`，跳过与当前可执行文件相同或名为 `abw` 的候选；`parse_json_output` 容忍前导日志行，取首个 `{` 开始的 JSON。

## 后果

- 正面：注入路径与 watch 逻辑可完全离线测试（假 WS server + 假 querier/injector）；未引入 TLS 依赖，编译时间可控。
- 负面：`wss://` 与 HTTPS 下载不在当前能力范围（CDP 本地调试端点均为 `ws://`/`http://`，不影响使用）；`Storage.setCookies` 只新增/覆盖，不删除浏览器已有 cookie。
