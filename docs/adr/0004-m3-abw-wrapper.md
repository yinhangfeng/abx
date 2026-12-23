# 0004. M3：`abw` wrapper 的参数解析、参数拼装与 session 注册

- 状态：已接受
- 日期：2026-12-19
- 后续变更：`abw` 的 `--remote` / `--node` 已由 [ADR 0026](0026-abw-cdp-node-scheme.md) 移除，外部目标改为原生 `--cdp` / `--auto-connect` 与 `--cdp node://...`；`--pin-tab` 不再自动注入。
- 相关：`docs/PRD.md`（F3）、`docs/DEV_PLAN.md`（M3）、`crates/abx-core/src/wrapper.rs`、`crates/abx/src/bin/abw.rs`、`crates/abx/src/agent_browser.rs`

## 背景

`abw` 是 agent-browser 的轻量 wrapper：默认刷新 state 并注入 `--state`，支持 `--no-cookie-sync` 与 `--remote`，并按 session 维护注册表供 `abx watch` 使用。

## 决策

1. **不用 clap 解析 abw 参数**：`--remote` 的取值可选且要与后续子命令（`abw --remote open <url>`）区分，改为手写扫描：`--no-cookie-sync`、`--strict-cookie-sync`、`--remote[=value]` 被 abw 消费；`--remote` 后紧跟的 token 只有纯数字端口或 `host:port` 才作为取值。`--` 保留在透传 argv 中，保证其后以 `-` 开头的参数在 agent-browser 侧仍按位置参数处理。
2. **纯逻辑放 `abx-core::wrapper`**：`WrapperArgs`、`RemoteSpec`、`LaunchMode`、`Plan`、`PlanInput`、`build_plan`、`resolve_session_name`、`is_info_command`、`has_flag`、`is_truthy`。bin 只负责读环境变量/配置、刷新 state、写注册表与 spawn。
3. **`--remote` 展开**：`Default` / `Port(p)` → `--cdp <port> --pin-tab`；`HostPort(hp)` → `--cdp http://<hp> --pin-tab`（既定事实：agent-browser `--cdp` 接受端口或 URL，不接受裸 `host:port`）。默认端口取 `config.remote.port`（`ABX_REMOTE_PORT` 或配置文件或 9222）。
4. **归类优先级**：纯信息命令（`--` 之前的 `-h/--help/-V/--version`）不刷新、不注入、不注册；`--remote` / `--cdp` / `--auto-connect` → external；`--no-cookie-sync` / `ABX_NO_COOKIE_SYNC` → disabled；显式 `--state` / `AGENT_BROWSER_STATE` → 不覆盖不刷新且记为 disabled（避免 watcher 向用户自定义 state 的 session 注入）；默认 → `--state <statePath>` 插在最前、刷新 state、managed。
5. **session 注册**：`--session <name>` / `--session=<name>`（`--` 之前）> `AGENT_BROWSER_SESSION`；拿不到名字时不注册（默认 session 名无法确定）。注册表写入在 spawn 之前，失败只告警不阻断。
6. **顶层 `--help` / `--version`**：`abw --help` / `-h` 输出 `agent-browser --help` 并在末尾附加 `--- abw 扩展 ---`（列出 `--no-cookie-sync`、`--remote`、`--node`、`abw skill` 等），不刷新 state、不注入、不写注册表；找不到或无法执行 agent-browser 时告警并仅输出扩展说明。`abw --version` / `-V` 仍打印 `abw <pkg version>`。
7. **state 刷新失败与缺失**：默认只警告继续启动，`--strict-cookie-sync` 下退出码 1；若最终 state 文件不存在，从 argv 中移除 `--state <path>` 并告警，避免 agent-browser 因缺失文件报错。
8. **opt-in session scope**：新增 wrapper 选项 `--session-scope <worktree|cwd|git-root|off>`（环境变量 `ABX_SESSION_SCOPE=<scope>`，CLI 优先）；取值非 `off` 且未显式传 `--session` / `AGENT_BROWSER_SESSION`、也不存在 `--session`/`--session=` 标志（含悬空形式）时，调用 `agent-browser session id --scope <scope> --prefix abw-<scope>` 生成 session id 并注入 `--session <id>`；生效优先级 `--session` > `AGENT_BROWSER_SESSION` > 自动作用域 session > agent-browser 默认 session；非法/缺失取值退出码 2；信息命令不触发自动推导且不解析 `ABX_SESSION_SCOPE`；外部 Chrome 目标和 disabled 模式仍套用 session 隔离但不注入 Cookie；推导失败或返回非法 id 时告警并回退默认 session。

## 后果

- 正面：参数拼装与注册归类全部可离线单测；bin 保持轻薄；集成测试用假脚本即可断言 argv 与退出码。
- 负面：显式 `--state` 的 session 记为 disabled 而非 managed（选择安全默认：不向自定义 state 的浏览器注入）；顶层 `abw --help` 依赖已安装的 agent-browser 才能显示完整原生帮助，缺失时只能显示 abw 扩展说明并给出告警。
