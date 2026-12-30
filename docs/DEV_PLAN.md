> 说明：M4/M6 及旧 v0.1 阶段中关于 agentcookie source/sink、`shared_secret`、`source.yaml`/`sink.yaml`、`listen_port` 与独立代理服务的描述是历史实现记录，已被 ADR 0016（abx 原生加密同步）取代；外部 agentcookie 下载/透传与钥匙串向导已由 ADR 0029（内置 Chrome Cookie 读取器与 `abx cookie setup-keychain`）取代；当前契约以 README、docs/DESIGN.md、docs/PRD.md 与 docs/adr/0016、0029 为准。

# abx 开发计划（交接给开发 Agent）

> **历史规划文档**：文中早期的 `source`/`sink` 独立角色、`abx relay`、`abx remote`、手工 token 等设计已被 ADR 0012 移除；当前已实现契约以 [README](../README.md)、[DESIGN](DESIGN.md) 与 [ADR 0012](adr/0012-unified-node-network-cookie-remote.md) 为准。


- 状态：M0–M6 全部完成（v0.1）；v0.2 节点网络基础、安全/可靠性加固与小步加固（协议版本/`req_id`、CSPRNG `stream_id`、TCP keepalive、中继清理、进程间文件锁）已完成（hub/node/connect + `abw --cdp node://`）
- 日期：2026-12-19（2026-12-21 更新小步加固与 ADR 0017 信任模型）
- 配套文档：产品需求 [`docs/PRD.md`](PRD.md)、开发约定 [`AGENTS.md`](../AGENTS.md)、架构决策 [`docs/adr/`](adr/)
- 仓库：`github.com/yinhangfeng/abx`（本地 `gwm` 布局：`/data00/home/yinhangfeng/onenet-workdir/github/yinhangfeng/abx`）

> 给接手 Agent 的提示：先完整阅读 `docs/PRD.md`、`AGENTS.md`、`docs/adr/0001-workspace-and-distribution.md`，再按本文件的里程碑顺序实现。PRD 是产品契约来源，本文件是执行层面的任务拆解与验收清单；两者冲突时以 PRD 为准并在 PR 中提出修正。

---

## 0. 当前状态（M0 已完成，commit `41f3ac7`）

仓库已初始化 Rust workspace 与 harness 基建：

```
Cargo.toml                  workspace（members: abx-core, abx）；workspace.dependencies / lints / profile
rust-toolchain.toml         stable + rustfmt + clippy
rustfmt.toml  clippy.toml  deny.toml  typos.toml  taplo.toml  .editorconfig  .gitignore
justfile                    install-tools / fmt / fmt-check / lint / doc / test / test-doc / deny / typos / taplo / check / coverage
AGENTS.md                   编码约定、目录结构、安全要求、Git/发布约定
LICENSE                     MIT
crates/abx-core/            纯逻辑库；目前只有 src/state.rs：BrowserState / StateCookie / SameSite / StateError + 2 个单测
crates/abx/                 可执行 crate：src/bin/abx.rs（clap 子命令骨架，全部返回"尚未实现"）、src/bin/abw.rs（参数骨架）、tests/cli.rs（4 个测试）
docs/PRD.md                 产品需求（F1–F11，M0–M6，开放问题）
docs/adr/                   0000 模板、0001 workspace 与分发决策
npm/abx-cli/                发布用 npm 主包（JS shim：bin/abx.js、bin/abw.js；lib/run.js）
scripts/publish-npm.sh      发布平台子包 abx-cli-<platform> 与主包 abx-cli
scripts/publish-cargo.sh    发布 abx-core 与 abx 到 crates.io
.github/workflows/          ci.yml（lint/test/hygiene/coverage）、release.yml（tag v* 构建 + npm/crates.io 发布）
.github/                    dependabot.yml、ISSUE_TEMPLATE、PULL_REQUEST_TEMPLATE
```

M0 已验证：`cargo fmt --check`、`cargo clippy --workspace --all-targets --all-features -- -D warnings`、`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`、`cargo test --workspace`（6 个测试）、`taplo fmt --check` 均通过。

M0 遗留/注意：

- `crates/abx/Cargo.toml` 目前只依赖 `clap`；`anyhow`、`tokio`、`abx-core`、`serde_json` 等按 M1 需求再逐个加入（workspace 里已声明版本，成员用 `.workspace = true`）。Cargo 1.100 会对未使用的依赖告警。
- `abx` 子命令目前全部是 clap 骨架并返回退出码 1；M1 起逐个替换为真实实现。
- 本地 n37 起初没有 `just` / `cargo-nextest` / `cargo-deny` / `typos` / `taplo`：`just install-tools` 可装，或直接跑 cargo 等价命令。开发机网络访问 `static.rust-lang.org` 可能超时，可用 `RUSTUP_DIST_SERVER=https://rsproxy.cn`；crates.io 慢时可用 `cargo --config 'source.crates-io.replace-with="rsproxy-sparse"' --config 'source.rsproxy-sparse.registry="sparse+https://rsproxy.cn/index/"' ...`（不要把这些个人镜像配置提交进仓库）。
- npm 发布通过 GitHub Actions OIDC Trusted Publishing（需在 npm 为 `abx-cli` 及 4 个平台包配置 Trusted Publisher，workflow 为 `release.yml`，允许 `npm publish`）；crates.io 发布需要仓库 Secret `CARGO_REGISTRY_TOKEN`（crates.io API token）。本地未登录 npm/crates.io。CI/release 工作流尚未在 GitHub 实际跑过。

---

## 1. 硬性约束（每个任务都必须遵守）

1. **只改 `github.com/yinhangfeng/abx` 这个仓库**，不要动原型仓库 `yinhangfeng/devkit` 里的 `packages/abk`（那是 TS 原型，保留作参考）。
2. **不 fork / 不内嵌修改 agent-browser 与 agentcookie**：只调用它们的二进制；agentcookie 由 abx 下载托管；agent-browser 由 `abw` 从外部解析。
3. **代码约定见 `AGENTS.md`**：
   - Rust 2024，`unsafe_code = forbid`，`clippy::all` + `pedantic`，`unwrap_used`/`expect_used`/`todo`/`unimplemented`/`dbg_macro` 为 deny（测试里豁免，见 `clippy.toml`）。需要压制 lint 用 `#[expect(..., reason = "...")]`，不用 `#[allow]`。
   - `abx-core` 保持纯逻辑、无 IO / 无进程 / 无网络；文件、进程、网络、systemctl/launchctl 调用放 `crates/abx`。
   - 库错误用 `thiserror`，二进制顶层用 `anyhow`。公共项写 `///` 文档注释（中文），注意 clippy `doc_markdown` 要求标识符用反引号、返回 Result 的函数要 `# Errors`。
   - 对外文案/文档/提交信息用中文；提交信息遵循 Conventional Commits。
4. **安全**：state / 注册表文件 0600、目录 0700；sidecar 只读打开；日志绝不输出 cookie 值；下载二进制必须校验 sha256（macOS 另验 `codesign`）；relay 默认只绑定回环；remote 隧道只绑定远端 `127.0.0.1`。
5. **校验链**：每个 PR 交付前必须通过 `just check`（或等价的 `cargo fmt --check` → `cargo clippy --workspace --all-targets --all-features -- -D warnings` → `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` → `cargo nextest run --workspace` → `cargo test --workspace --doc` → `cargo deny check` → `typos` → `taplo fmt --check`）。至少也要通过 fmt / clippy / test。
6. **测试驱动**：新增行为必须有对应单测或集成测试；不要依赖真实时间/真实网络/真实 agentcookie（用依赖注入、`tempfile`、本地假 CDP WebSocket 服务器、假 `agent-browser` 脚本）。
7. **提交邮箱**：本仓库本地 git 配置已设 `user.email = yinhangfeng@gmail.com`，不要改回公司邮箱。
8. 不要引入未列入 `deny.toml` 许可证白名单的依赖；不要使用 wildcard 版本；不要提交个人镜像配置或 `target/`。

---

## 2. 架构总览（实现前先对齐）

```
Mac Chrome ──agentcookie source --watch --skip-local-storage──▶ n37:9999 (abx relay) ──▶ 127.0.0.1:9999 (agentcookie sink)
                                                                                              │
                                                                                              ▼
                                                                              ~/.agentcookie/cookies-plain.db（sidecar，只读）
                                                                                              │ abx sync（必要时）/ abx watch
                                                                                              ▼
                                                                              ~/.cache/abx/state.json（storageState JSON）
                                                                                              │
                                        ┌────────────────────��────────────────────────────┴────────────────────────────┐
                                        ▼                                                                               ▼
                     abw（agent-browser 启动时注入 --state）                                           abx watch / abx inject（运行中）
                                                                                                         │ 注册表：~/.cache/abx/sessions.json
                                                                                                         ▼
                                                                                        活跃 managed session 的 Chrome（CDP Storage.setCookies）

Mac Chrome 9222（Allow remote debugging）◀── ssh -R（abx remote up，Mac 端）──▶ n37 127.0.0.1:9222 ◀── abw --remote / abx inject --cdp
```

**两个二进制**

- `abx`：环境编排（init / uninstall / relay / watch / inject / remote / skill / doctor / status）+ 包装 agentcookie（`abx agentcookie <args...>` 透传）。
- `abw`：agent-browser wrapper。默认刷新 state 并注入 `--state <statePath>`，可关闭，支持 `--remote` 连接本地 Chrome。

**路径与默认值（环境变量可覆盖，集中定义在 `crates/abx/src/paths.rs`，纯计算部分可放 `abx-core`）**

| 常量 / 环境变量 | 默认值 | 说明 |
| --- | --- | --- |
| `ABX_STATE_PATH` | `~/.cache/abx/state.json` | 生成的 storageState |
| `ABX_SIDECAR_DB` | `~/.agentcookie/cookies-plain.db` | agentcookie sidecar |
| `ABX_CONFIG` | `~/.config/abx/config.toml` | 配置文件 |
| `ABX_CACHE_DIR` | `~/.cache/abx` | 注册表、remote pid/log |
| `ABX_DATA_DIR` | `~/.local/share/abx` | 托管的 agentcookie 二进制等（macOS 另可放 `~/Library/Application Support/abx`，v1 统一用 XDG 风格路径即可） |
| `ABX_AGENT_BROWSER` | 未设置 | 覆盖真实 agent-browser 路径 |
| `ABX_REMOTE_HOST` / `ABX_REMOTE_PORT` | 无 / `9222` | remote 隧道默认 SSH 主机 / 端口 |
| `ABX_NO_COOKIE_SYNC` | 未设置 | `=1` 等同 `abw --no-cookie-sync` |
| `ABX_AGENTCOOKIE` | 未设置 | 覆盖托管 agentcookie 二进制路径（测试用） |

**统一 JSON 输出**：成功 `{ "ok": true, "data": ... }`；失败 `{ "ok": false, "error": "..." }`。带 `--json` 的命令必须输出到 stdout 且只有这一个 JSON 对象。

**退出码约定**：`0` 成功；`1` 运行错误 / 未找到目标 / 同步失败；`2` 参数用法错误；`abw` 透传被包装进程退出码，找不到 agent-browser 返回 127，被信号终止返回 128 + 信号（或直接按 Rust 惯例返回 128+signum，PRD 约定 128 即可，保持一致并在 help 文档说明）。

---

## 3. 里程碑与任务卡

> 建议按里程碑拆 PR（一个 PR 一个里程碑，或一个里程碑内按任务分多个 PR）。每个任务完成后勾掉复选框并更新 PR 描述里的验收证据（测试名/命令输出）。

### M1 — 核心纯逻辑 + `abx sync` + `abx relay`（历史设计，已完成；`abx relay` 已被 ADR 0012 移除）

**M1.1 配置模块（`abx-core::config` + `crates/abx/src/config.rs`）**

- `~/.config/abx/config.toml`（`ABX_CONFIG` 覆盖），字段草案见 PRD F11：`agent_browser_path`、`state_path`、`sidecar_db`、`watch.interval_ms`、`relay.listen`、`relay.target`、`remote.host`、`remote.port`、`domain_allowlist`、`domain_blocklist`、`cookie.max`（默认 3000）。
- 优先级：CLI 参数 > 环境变量 > 配置文件 > 默认值。
- 缺文件时用默认值；格式错误返回明确错误（含文件路径与 toml 行号）。
- 域过滤规则：支持精确 host（`example.com`）、前缀点（`.example.com` 表示含子域）、通配 `%.example.com`；allowlist 非空时只保留匹配项，blocklist 优先剔除。规则要做成纯函数在 `abx-core` 里单测。
- 验收：`cargo test -p abx-core` 覆盖：空配置默认值、env 覆盖、非法 TOML 报错、allowlist/blocklist/通配/后缀不误伤（`evil-example.com` 不匹配 `example.com`）。

**M1.2 sidecar → storageState（`abx-core::state` 扩展）**

- 新增纯函数 `row_to_state_cookie(row, now_unix_secs)` 与 `build_state(rows, now_unix_secs, options { max_cookies, allowlist, blocklist }) -> (BrowserState, StateBuildStats)`；`StateBuildStats { total, kept, expired, sealed_skipped, dropped_by_cap, bytes }`。
- 规则（与 PRD F4 / 原型一致）：
  - 跳过空 `name` / 空 `host_key`；跳过 `value` 以 `agc1:` 开头（sealed）；跳过已过期；`has_expires=1` 且 `expires_utc` 无法解析按过期处理。
  - Chrome 1601 纪元微秒 → Unix 秒：`micros / 1_000_000 - 11_644_473_600`（整数向下取整）；`has_expires=1` 或 `is_persistent=1` 才算有过期时间，否则 `expires=-1`、`session=true`。
  - `SameSite`：-1 → `None`（不写字段，序列化时省略）；0→`None`、1→`Lax`、2→`Strict`；`None` 且非 Secure → 降级 `Lax`。
  - `size` = `name` 字节数 + `value` 字节数（与 Chrome 口径一致，原型如此）。
  - 按 `last_access_utc` 升序，超过 `max_cookies`（默认 3000）丢弃前面的（最久未用）。
  - 输出 `{ "cookies": [...], "origins": [] }`，序列化字段名：`name,value,domain,path,expires,size,httpOnly,secure,session,sameSite`（camelCase，`sameSite` 可省略）。
- IO 层放 `crates/abx/src/sync.rs`：用 `rusqlite`（bundled feature）只读打开 sidecar，SQL 中 `CAST(expires_utc AS TEXT)` / `CAST(last_access_utc AS TEXT)` 读出避免 i64 溢出（真实值是 `13476619201693726` 级别）。
- 原子写入：先写同目录临时文件（mode 0600），再 rename；目录 mode 0700；仅当 state 不存在或 state mtime < sidecar mtime 或 `--force` 时重建。
- `abx sync [--force] [--json]`：成功输出 `{ ok, data: { statePath, sidecarDb, rebuilt, stats } }`。sidecar 不存在：`rebuilt:false`、`stats:null`，退出码 0（或给出警告；与原型一致：不报错）。
- 验收：单测覆盖映射、过期/非法/sealed 过滤、3000 上限保留最近、SameSite 降级、`__Host-`/前导点 domain 保留、mtime 增量重建、文件权限 0600/目录 0700、`--json` 字段。

**M1.3 `abx relay`**

- `abx relay [--listen host:port] [--target host:port]`（缺省读配置，默认 `127.0.0.1:9999` → `127.0.0.1:9999`；本机实际部署会用 `--listen <hub-host>:9999` 这类显式地址）。
- 用 `tokio::net::TcpListener` + 每连接 `tokio::spawn` 双向 `copy_bidirectional`；连接错误只记录日志并关闭该连接，不退出进程；支持 SIGINT/SIGTERM 优雅关闭。
- `parse_host_port` 支持 `host:port`、`port`（缺省 127.0.0.1）和 `[::1]:port`，非法输入返回用法错误（退出码 2）。
- 验收：集成测试（或用 `tokio::test`）起本地 echo server → relay → 客户端写读回显；目标端口不可达时 relay 仍存活、后续连接仍能成功。

**M1.4 收尾**

- 在 `crates/abx-core/src/lib.rs` 导出新模块；`crates/abx` 引入 `abx-core`、`anyhow`、`tokio`、`serde_json`、`rusqlite`、`toml`、`directories`（或 `etcetera`）、`tempfile`（如需要）。
- 校验链全绿后提交：`feat: 实现配置、sidecar 转 storageState、abx sync 与 abx relay`。

**M1 实施备注（已交付）**

- 工作区依赖新增：`toml = "1"`、`rusqlite = { version = "0.44", features = ["bundled"] }`、`tempfile = "3"`（dev）；`tokio` 增加 `io-util` feature（`copy_bidirectional`）。`abx` crate 新增 `src/lib.rs`（暴露 `config` / `sync` / `relay` 模块供 bin 与测试复用）。
- 配置：`abx-core::config::Config`（`#[serde(default)]`，未知字段忽略以向前兼容）、`DomainRules` / `DomainPattern`（原文说「域」我写成 `Domain` 前缀）；除文档列出的环境变量外，额外支持 `ABX_WATCH_INTERVAL_MS`、`ABX_RELAY_LISTEN`、`ABX_RELAY_TARGET` 覆盖 `[watch]` / `[relay]`。路径优先级由 `config::load_from` 合并（env > 配置文件 > 默认），配置里 `~/` 会按 `HOME` 展开。
- state：`StateBuildStats.bytes` 定义为生成的 state JSON 字节数；域过滤发生在逐行映射之前；`row_to_state_cookie` 返回 `Result<StateCookie, RowSkip>`（`RowSkip = EmptyNameOrHost | Sealed | Expired`）。`abx-core::state::SidecarRow` 直接承载 `CAST(... AS TEXT)` 读出的时间戳字符串。
- sync：sidecar 只读打开（`SQLITE_OPEN_READ_ONLY`），SQL 用 `CAST(expires_utc AS TEXT)` / `CAST(last_access_utc AS TEXT)`；`write_atomic` 写同目录临时文件（0600）并 `fsync` 后 rename，目录设为 0700。`abx sync` 在 sidecar 不存在时打印提示并以 0 退出，`--json` 输出 `rebuilt:false, stats:null`。
- relay：`abx-core::net::parse_host_port` 返回 `HostPort { host, port }`，再由 tokio `lookup_host` 解析为 `SocketAddr`；`--listen`/`--target` 非法时退出码 2（stderr 提示）；`abx relay::serve` 对每连接 `tokio::spawn`，SIGINT/SIGTERM 优雅退出。
- 测试：`cargo test --workspace` 共 54 个（abx-core 32、abx 单元 12、CLI 集成 10）。

### M2 — CDP 注入 + session 注册表 + `abx inject` + `abx watch`（已完成）

**M2.1 session 注册表（`abx-core::registry` + 文件读写）**

- 文件 `~/.cache/abx/sessions.json`（0600，原子写；`ABX_CACHE_DIR` 覆盖）。结构建议：
  ```json
  { "version": 1, "sessions": { "<name>": { "cookieSync": true, "kind": "managed", "updatedAt": 1766... } } }
  ```
- `kind`: `managed` | `external`；`cookieSync=false` 表示 disabled（`--no-cookie-sync` 启动）。
- 读写函数放 `crates/abx/src/registry.rs`（带文件锁可选）；表驱动纯逻辑（合并/覆盖规则、过期清理）放 `abx-core`。
- 验收：同名 session 后写覆盖前写；损坏 JSON 容错（视为空并备份/记录警告）。

**M2.2 CDP 注入（`crates/abx/src/cdp.rs` + `abx-core` 映射纯函数）**

- `state_cookie_to_cdp_param(c)` 与原型一致：
  - 带前导点的 `domain` 才写 `domain`（域 cookie），否则不写（host-only）。
  - `__Host-` 前缀：强制 `secure=true`、`path="/"`、不写 `domain`。
  - `url`：`{https|http}://{host_without_leading_dot}{path}`。
  - `expires`：session cookie（`session=true` 或 `expires<=0`）不写。
  - `sameSite`：`None` 且非 Secure 降级 `Lax`。
- 用 `tokio-tungstenite` 连接浏览器级 WebSocket，发 `{ id, method: "Storage.setCookies", params: { cookies: [...] } }`；每 500 条分块，单块超时 15s；等对应 id 的响应；CDP 返回 error 时记录到 errors 不抛；空列表直接返回。
- 注入只新增/覆盖（`Storage.setCookies`），**不删除**浏览器已有 cookie。
- `abx inject --session <name> [--no-sync] [--json]`：调 `agent-browser --session <name> --json get cdp-url` 取 ws URL 后注入（不要求已注册）。
- `abx inject --cdp <ws://... | http://host:port> [--no-sync] [--json]`：`http://` 时先 `GET /json/version` 取 `webSocketDebuggerUrl`。
- `abx inject --all-managed [--no-sync] [--json]`：对注册表中所有 managed session 执行一次注入。
- 验收：假 WebSocket 服务器测试分块、错误响应、超时；纯函数映射测试覆盖 `__Host-`、前导点、SameSite 降级、session cookie。

**M2.3 `abx watch`**

- `abx watch [--interval <ms>] [--dry-run] [--json]`（默认 5000ms，最小 500ms）。
- 每轮：sidecar mtime 变化（或首轮/重启/显式触发）→ `ensure_state_fresh` → 读注册表 → 只处理 `cookieSync=true && kind=managed` → `agent-browser session list --json` 取活跃 session 交集（不在活跃列表的注册项清理掉）→ 对每个取 `get cdp-url` → 注入。
- 单 session 失败记日志继续；每轮输出汇总日志（带时间戳）。
- `--dry-run`：列出将注入的 session 与跳过的原因（disabled / external / 未注册 / 不活跃），不发 CDP。
- 注入条件与时机：sidecar 未变化且非首轮不重注入；首轮强制检查一次。
- `agent-browser` 命令解析封装成可注入 runner（测试时用假 runner 返回固定 JSON），不要直接 `Command::new` 散落各处。
- 验收：`watchTick` 级测试：重建 state、2 个活跃 managed + 1 个 disabled + 1 个 external + 1 个未注册 → 只注入 2 个；单 session 报错不影响其他；`--dry-run` 输出结构；子进程 runner 的 JSON 解析容忍前导日志行（取首个 `{` 开头行或整段 JSON）。

**M2 实施备注（已交付）**

- 依赖：工作区新增 `futures-util = "0.3"`、`tokio-tungstenite = "0.30"`（未引入 reqwest/ureq；`http://host:port` 的 `/json/version` 用 tokio `TcpStream` 手写 GET，响应按 `Content-Length` 读取，超时 5s）。
- 注册表：`abx-core::registry::{Registry, SessionEntry, SessionKind, REGISTRY_VERSION}`；`Registry::parse` 对缺少 `cookieSync` / `kind` / `updatedAt` 的条目按默认值容错（`cookieSync=false`、`managed`、`0`）；`RegistryStore::load` 在 JSON 损坏时把原文件重命名为 `sessions.json.bak.<ts>` 并打印警告，按空表继续；`save` 走 `write_atomic`（0600）。
- CDP 映射：`abx-core::cdp::{state_cookie_to_cdp_param, state_cookies_to_cdp_params, CdpCookieParam, CdpSameSite, CDP_CHUNK_SIZE=500, CDP_CHUNK_TIMEOUT_SECS=15}`；`SameSite=None` 且非 Secure 降级 `Lax`；session cookie 或 `expires<=0` 不写 `expires`；`CdpCookieParam` 序列化为 camelCase（`httpOnly` / `sameSite`），`None` 字段省略。
- 注入 IO：`abx::cdp::{CookieInjector, CdpInjector, inject_cookies, inject_cookies_with_timeout, resolve_ws_url, InjectionReport}`；`CookieInjector::inject` 返回 `Pin<Box<dyn Future + Send>>`（不引入 `async_trait`）；连接/发送/读超时合并计为错误，CDP `error` 记入 `InjectionReport.errors`；注入前忽略非匹配 id 的事件，并回应 Ping。
- `abx inject`：`--session` / `--cdp` / `--all-managed` 由 clap 互斥，且运行时检查必须三选一（不满足退出码 2）；`--cdp` 不需要 agent-browser；`--session` 不要求已注册；`--all-managed` 先清理不活跃注册项（存在 `pruned` 时落盘），活跃但未注册的 session 记 `skipped(reason=unregistered)`；`--json` 输出 `{ok, data:{injected, skipped, errors}}`，`ok = errors.is_empty()`，存在 errors 时退出码 1（data 仍保留）。
- `abx watch`：`watch::tick` 是纯 IO 编排（可注入 `SessionQuerier` / `CookieInjector`），`watch::run` 首轮无条件 tick，之后按 sidecar mtime 变化触发，`--interval` 小于 500ms 时钳到 500ms；`--json` 每轮一行 `{ok, data:{dryRun, stateRebuilt, wouldInject, pruned, injected, skipped, errors}}`；`--dry-run` 不注入、不落盘注册表。
- `agent-browser` 解析：`AgentBrowser::resolve` 顺序为 `ABX_AGENT_BROWSER` / 配置 `agent_browser_path`（存在即用）→ `PATH`（跳过与当前 `abx` 同一可执行文件或名为 `abw` 的候选）；JSON 输出解析 `parse_json_output` 容忍前导日志行（取首个 `{` 起的 JSON）。
- 测试：`cargo test --workspace` 共 88 个（abx-core 43、abx 单元 32、CLI 集成 13）。

### M3 — `abw`（agent-browser wrapper）（已完成）

**M3.1 参数解析与目标解析**

- `abw [--state node:<source-uid> | --profile node:<source-uid>] [--no-cookie-sync] [--strict-cookie-sync] [--session-scope <worktree|cwd|git-root|off>] [--cdp <port|url|node://[<hub>/]<id>[:port]>] [--auto-connect] [--pin-tab|--no-pin-tab] <agent-browser 参数...>`，`--` 强制后续透传；`--state node:<uid>` 注入一次性远端快照，`--profile node:<uid>` 使用自动创建并随快照更新的托管 profile，省略节点选择器不注入远端 Cookie；原生 `--profile <name|path>` 透传。
- 真实 `agent-browser` 解析顺序：`ABX_AGENT_BROWSER` → 配置 `agent_browser_path` → PATH 中 `agent-browser` → 报错（退出码 127，提示 `npm i -g agent-browser` 或设置 `ABX_AGENT_BROWSER`），并且必须跳过自己的 shim（若解析到的路径指向 abw 自身）。
- 纯逻辑放 `abx-core::wrapper`（解析/参数拼装），单测覆盖所有参数组合。

**M3.2 参数拼装规则**

| 条件 | 行为 |
| --- | --- |
| 默认（未指定 `--state/--profile node:<uid>`） | 不刷新 state、不注入 Cookie、不创建 profile；session 记为 disabled（`--no-cookie-sync` 同） |
| `--state node:<source-uid>` | 刷新对应 source 快照并在最前面注入 `--state <cache>/states/<uid>.json`；无快照退出 1，刷新失败默认告警并剥离 `--state` 继续、strict 退出 1 |
| `--profile node:<source-uid>` | 自动创建 `<data_dir>/profiles/node/<uid>`（0700），替换为 `--profile <绝对路径>`；启动前静默 `state load` bootstrap 最新快照，运行中由 watcher 增量注入；活跃 session 复用/占用校验，失败按 strict 策略处理 |
| `--no-cookie-sync` 或 `ABX_NO_COOKIE_SYNC=1` | 不刷新 state、不注入 `--state`；记录该 session 为 disabled |
| 用户已显式传 `--state` / 设置 `AGENT_BROWSER_STATE` | 不覆盖、不刷新 state |
| `--cdp <port|url>` / `--auto-connect` | 原生透传；跳过 state 注入与刷新；记录为 external |
| `--cdp node://[<hub>/]<id>[:port]` | 经节点网络连接远端 Chrome：为 session 建/复用常驻本地转发器，改写为 `--cdp <本地端口>` 或 `--cdp ws://127.0.0.1:<本地端口><path>`；不注入 state；记录为 external；不自动加 `--pin-tab` |
| `--pin-tab` / `--no-pin-tab` | agent-browser 原生选项，原样透传；不参与冲突校验 |
| `--session-scope <worktree|cwd|git-root|off>` / `ABX_SESSION_SCOPE=<scope>` | opt-in 按作用域生成并注入 `--session`；CLI 优先，`off` 关闭；外部目标/disabled 模式仍套用隔离但不注入 Cookie；推导失败回退默认 session；信息命令不解析环境变量 |
| `--help` / `--version` / `skills ...` / `session id ...` | 纯信息命令，不刷新、不注入、不注册、不触发 session 自动推导；`abw --help` 额外拼接 abw 扩展说明 |

- 直接 spawn agent-browser 并透传 stdio / 退出码（`std::process::Command` 或 `tokio::process`，继承 stdin/stdout/stderr）。
- 验收：集成测试用假 `agent-browser` 脚本（打印收到的 argv 到文件后退出指定码）验证：默认注入 `--state`；`--no-cookie-sync` 不注入；显式 `--state` 不覆盖；`--cdp 9222` 原样透传且不注入 `--state`；`--remote` / `--node` 返回迁移错误；退出码透传；找不到 agent-browser 时 127 + 提示；递归保护。

**M3.3 session 注册**

- session 名解析：`--session <name>` > `AGENT_BROWSER_SESSION` > `--session-scope` / `ABX_SESSION_SCOPE` 自动生成的 session > 默认 session（若无法确定则不注册，只做 state 注入）；存在 `--session`/`--session=` 标志（含悬空）时不自动生成。
- 每次 `abw` 调用（非纯信息命令）更新 `~/.cache/abx/sessions.json`：`managed`（cookieSync:true）/ `disabled`（cookieSync:false）/ `external`（kind:external）。
- 注意 `abw --no-cookie-sync` 对已运行中的同名 session：不执行注入。
- 验收：单元/集成测试验证注册表写入与覆盖规则。

**M3 实施备注（已交付）**

- 纯逻辑：`abx-core::wrapper`（`parse_args` / `build_plan` / `resolve_session_name` / `is_info_command` / `NodeSpec` / `LaunchMode` / `Plan` / `PlanInput` / `is_truthy`）。
  - `parse_args` 手写解析：`--no-cookie-sync`、`--strict-cookie-sync`、`--cdp node://...` 由 abw 消费；其他 `--cdp` 原样透传；`--remote`/`--node` 直接返回迁移错误；遇到 `--` 时保留分隔符并把其后所有参数原样透传；其余参数保序透传。
  - `--cdp node://...` 展开：解析 hub/节点/端口后建常驻转发器，改写为 `--cdp <本地端口>` 或 ws URL；不追加 `--pin-tab`。
  - 优先级：纯信息命令（`-h/--help/-V/--version`，只看 `--` 之前）→ 不刷新、不注入、不注册；`--cdp`（含 `node://`）或 `--auto-connect` → external、不注入不刷新；`--no-cookie-sync` / `ABX_NO_COOKIE_SYNC` 真值 → disabled；显式 `--state` 或 `AGENT_BROWSER_STATE` 非空 → 不覆盖不刷新且记为 disabled（避免 watcher 向自定义 state 的 session 注入）；默认 → 最前面插入 `--state <statePath>` 并刷新 state。
  - session 名：`--session <name>` / `--session=<name>`（`--` 之前）> `AGENT_BROWSER_SESSION`；都无则不注册（只注入）。
- `abw` 二进制：`abw --help`/`-h` 先执行 `agent-browser --help`，再追加 abw 扩展说明（找不到 agent-browser 时告警并只输出扩展说明；不刷新、不注入、不注册）；`abw --version`/`-V` 输出 `abw <pkg version>`；其余参数交给 `parse_args`；agent-browser 缺失退出码 127 并提示 `npm i -g agent-browser` / `ABX_AGENT_BROWSER`；配置解析失败时打印警告并退回默认配置。
- 刷新 state：`plan.refresh_state` 时调用 `sync()`；失败时默认只警告继续，`--strict-cookie-sync` 下退出码 1；若最终 state 文件不存在则从 argv 中移除 `--state <path>` 并告警。注册表更新在 spawn 之前完成（`RegistryStore`，失败只告警不阻断）。
- 退出码：正常退出原样透传（超出 u8 钳位到 255）；被信号终止按 `128 + signal`；spawn 失败（NotFound）127。
- 测试：新增 `abx-core::wrapper` 14 个单测 + 8 个 `abw` CLI 集成测试（假 agent-browser 脚本记录 argv）：默认注入 state 并注册 managed、`--no-cookie-sync`、显式 `--state`、`--remote` / `ABX_REMOTE_PORT` / 显式 `--cdp`、退出码透传 + `AGENT_BROWSER_SESSION`、缺失 127 提示、PATH 中指向 abw 自身的 shim 被跳过。`cargo test --workspace` 共 109 个（abx-core 57、abx 单元 32、CLI 集成 20）。

### M4 — `abx init` / `abx uninstall`、`abx agentcookie` 包装与 agentcookie 下载（已完成）

**M4.1 托管 agentcookie 二进制**

- 存放 `~/.local/share/abx/bin/agentcookie-<version>`（`ABX_DATA_DIR` 覆盖）。
- 版本固定先以 `v1.11.0` 或当前稳定版（实际下载 URL 以 `github.com/mvanhorn/agentcookie/releases` 为准；实现前用 `gh release view` 核实 asset 命名与 checksum 文件格式）。下载后校验 sha256；macOS 额外 `codesign --verify --deep --strict` 验证 Apple Developer ID 签名。
- **实现注意**：下载源可能无法直连（GitHub https 被拦）；提供 `ABX_AGENTCOOKIE_MIRROR` 或允许用户把二进制放到托管路径后 `abx agentcookie --version` 直接使用。`agentcookie` 相关网络请求不得放在单测里。
- `abx agentcookie <args...>`：找到托管二进制后原样透传参数、stdio 与退出码；找不到时提示 `abx init` 并退出 127。
- 验收：单元测试 mock 下载器（trait/闭包注入）验证 sha256 校验失败拒绝、版本路径、透传；手动在 n37 上 `abx agentcookie --version` 验证（n37 已有 `~/.local/bin/agentcookie` 可参考/复用路径）。

**M4.2 `abx init`（macOS source / Linux sink）与 `abx uninstall`**

- `abx init [--as <source|sink|sink-only|runner>] [--dry-run]`：按 OS 自动推断角色（macOS→source，Linux→sink）。所有改动幂等、带 `# managed by abx` 标记；`--dry-run` 只打印动作。
- Linux sink：
  - 生成 `~/.config/agentcookie/sink.yaml`（若已有则保留/合并，备份一份）：`listen.addr` 默认 `127.0.0.1:9999`、`live_cdp.enabled: false`、`skip_chrome_sqlite: true`（shared_secret/配对由用户已有配置提供，不要覆盖）。
  - 生成并 enable systemd user 单元：`agentcookie-sink.service`（`%h/.local/bin/agentcookie sink` 或托管路径）、`abx-relay.service`（`abx relay --listen <ip>:9999 --target 127.0.0.1:9999`，监听地址来自配置/参数）、`abx-watch.service`（`abx watch`）；`Environment=PATH=...` 说明不够就提醒用户。调用 `systemctl --user daemon-reload`，失败时给出明确手工命令。
  - `--as sink-only` 只装 relay+watch（不配置 sink，用于 sink 已在别处运行）。
- macOS source：
  - 生成 `~/.config/agentcookie/source.yaml`（若已有则备份/不覆盖关键字段：`sink.url`、`chrome.db_path`、`security.shared_secret`；`sink.url` 由 `--sink-url` 或交互/配置提供，缺失时提示并跳过该文件写入）。
  - 生成 `~/Library/LaunchAgents/com.yinhangfeng.agentcookie-source.plist`（label 同前）；ProgramArguments 必须包含 `--skip-local-storage`（必须保留：localStorage 体量太大会把 POST 撑超时导致同步退避）；`RunAtLoad`、`KeepAlive SuccessfulExit=false`、`ThrottleInterval 10`、日志 `~/.agentcookie/agentcookie-source.log`；`launchctl bootstrap`。
  - 安装全局 skill（默认覆盖 `~/.agents/skills/agent-browser/`）与 `abw`（见 M5）；提示在 Chrome 中启用远程调试（如需 `--remote`）。
- `abx uninstall [--dry-run]`：删除 abx 生成的 systemd unit / LaunchAgent / skill（若有备份则恢复）/ 配置（保留数据目录选项另行确认）；不要删用户的 agentcookie 配置主文件，除非带标记。
- 验收：核心生成逻辑做成纯函数/字符串模板单测（plist content 必须含 `--skip-local-storage`；sink.yaml 必须含 `live_cdp.enabled: false` 与 `skip_chrome_sqlite: true`）；文件写入/命令执行用 trait 注入在测试中 mock；`--dry-run` 不改文件。

**M4 实施备注（已交付）**

- 新增模块：`system`（`System` trait + `RealSystem`，文件/目录/命令/uid/macOS 判断均可注入 mock）、`templates`（纯字符串模板）、`skill`（改版 skill 安装/卸载/备份恢复）、`agentcookie`（下载校验与代理）、`init`（`init` / `uninstall` 编排）。
- 模板：`config.toml`、`sink.yaml`、`source.yaml` 与 systemd 单元均带 `# managed by abx`，LaunchAgent plist 带 `<!-- managed by abx -->`；`sink.yaml` 已有内容时仅补齐缺失的 `live_cdp`/`skip_chrome_sqlite`/`listen` 并保留用户字段（写前备份 `*.bak.<ts>`）；`source.yaml` 已有内容时保留，缺 `--sink-url` 则跳过并警告；plist 必含 `--skip-local-storage`、`RunAtLoad`、`KeepAlive SuccessfulExit=false`、`ThrottleInterval 10`。
- `abx init [--as <source|sink|sink-only|runner>] [--dry-run] [--sink-url <URL>]`：按 OS 推断角色；写 `~/.config/abx/config.toml`（0600，仅不存在时）；非 runner 角色先确保托管 agentcookie（`~/.local/share/abx/bin/agentcookie-<version>`，默认 `v1.11.0`，`ABX_AGENTCOOKIE` 直接指定已有二进制、`ABX_AGENTCOOKIE_MIRROR`/`ABX_AGENTCOOKIE_ASSET` 覆盖下载源，下载用系统 `curl`，sha256 校验，macOS 额外 `codesign --verify --deep --strict`）；sink 生成 `sink.yaml` 与 3 个 systemd user 单元（`agentcookie-sink.service`、`abx-relay.service`、`abx-watch.service`）并调用 `systemctl --user daemon-reload` 与 `enable --now`，sink-only 仅生成 relay+watch；source 生成 `source.yaml`、LaunchAgent plist（`launchctl bootout/bootstrap`）并安装 skill（`abw` 由安装渠道提供，`init` 不再复制或链接 `~/.local/bin/abw`）；`systemctl`/`launchctl` 失败时降级为警告并给出可手工执行的命令；`--dry-run` 不写文件、不执行命令，动作以 `[dry-run]` 前缀输出。
- `abx uninstall [--dry-run]`：仅删除带 managed 标记的 systemd 单元 / LaunchAgent / 配置，非托管文件保留并提示；停用移除的单元；skill 有备份则恢复否则删除；保留数据目录。
- `abx agentcookie <args...>`：禁用 clap 对子命令的 `--help/--version` 拦截，参数原样转发给托管二进制并透传退出码（信号 128+n）；找不到时打印提示并退出 127。
- 测试：新增 `abx` 单元测试至 68 个（模板/plist/合并、skill 转换与备份恢复、sha256/codesign/下载幂等/代理退出码、init 各角色/uninstall/dry-run/失败降级）与 4 个 CLI 集成测试（init dry-run、sink init→幂等→uninstall 回合、agentcookie 缺失 127、参数与退出码透传）；`cargo test --workspace` 共 149 个（abx-core 57、abx 单元 68、CLI 集成 24）。
- 限制：本机无法访问 `github.com` https，agentcookie Release asset 命名（`agentcookie-<os>-<arch>`）与 `checksums.txt` 格式按常见约定实现并以 mock 下载器验证，真实下载与 n37/Mac 端到端待有网环境验证；`codesign` 仅 macOS 运行时调用。

### M5 — `abx remote`、`abx skill`、`abx doctor/status`（历史设计，已完成；`abx remote` 已被 ADR 0012 移除）

**M5.1 `abx remote up|status|down`（Mac 端反向隧道，对应"远端 abw 连本地 Chrome"）**

- `abx remote up [--host <ssh-host>] [--port <port>]`：
  - 先探测本机 `127.0.0.1:<port>` 是否可连（TCP connect，超时 1.5s）；不可连则报错：提示在 Chrome 打开 `chrome://inspect/#remote-debugging` 开启「Allow remote debugging」，不启动 ssh。
  - 后台 detached 进程运行看护循环：`while true; do ssh -o BatchMode=yes -o ExitOnForwardFailure=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -N -R 127.0.0.1:<port>:127.0.0.1:<port> <host>; sleep 3; done`（用 `setsid`/进程组或 Unix `pre_exec` 保持组，确保 `down` 能连 ssh 子进程一起杀）。
  - pid 写 `~/.cache/abx/remote-<port>.pid`，输出追加到 `~/.cache/abx/remote-<port>.log`（0600）。
  - 已在运行则提示并返回已有 pid。
- `abx remote status [--host] [--port] [--json]`：根据 pid 文件 + 进程存活（`kill(pid, 0)`）判断；输出 `{ pid, running, host, port, logPath, pidPath }`。
- `abx remote down [--host] [--port]`：对进程组发 SIGTERM，删除 pid 文件。
- 远端使用：`abw --cdp node://mac-1` 经节点网络连接 Mac Chrome（历史 `abw --remote` 已移除，迁移为原生 `--cdp`）。
- 验收：参数构建函数与 pid 状态纯函数单测；`startRemote` 在端口未监听时报错且不 spawn（注入 probe/spawn mock）；`probeLocalPort` 对本地监听/未监听端口的测试。

**M5.2 `abw skill install|uninstall` 与 `abx skill show`**

- 当前实现以 ADR 0014 为准，两份 skill 分离：
  - `abx skill show [--json]` 只读输出内置的 abx 自身 skill（`crates/abx/skills/abx/SKILL.md`，`name: abx`，不落盘、不安装）；`abx` 不提供 skill install/uninstall。输出保证以换行结尾。
  - `abw skill install [--force] [--dry-run]` 读取官方 agent-browser skill（找不到时用内置 stub），替换 `agent-browser` → `abw` 并追加「abx 扩展」章节与 `<!-- managed by abx -->`，写入 `~/.agents/skills/agent-browser/SKILL.md`（已有且未 `--force` 拒绝覆盖；安装前校验 frontmatter；目标内容与已有内容一致时跳过备份与重写；覆盖前备份 `SKILL.md.bak.<timestamp>`，同秒冲突追加序号）。
  - `abw skill uninstall [--dry-run]` 恢复最新备份；无备份时仅删除带 `<!-- managed by abx -->` 标记的托管文件，非托管文件保留并提示。
  - `abx init` 自动安装 `abw` 并强制安装改版 skill（内容未变化时不重复备份）；`abx uninstall` 恢复/删除。

**M5.3 `abx doctor` / `abx status`**

- `abx doctor [--json]`：检查项（每项 `{ name, status: ok|warn|fail, detail }`）：
  - agent-browser 解析路径与版本（`--version`）；
  - 托管 agentcookie 二进制存在性与版本；
  - sidecar 存在性、mtime、行数（只读 SELECT COUNT）；
  - state 文件存在性、mtime、cookies 数量（读 JSON）；
  - config 是否可解析；
  - Linux：systemd user 单元状态（`systemctl --user is-active ...`，可用注入 runner mock）；relay/sink 监听端口（尝试连接 `127.0.0.1:9999`）；
  - macOS：LaunchAgent（`launchctl print`）；
  - session 注册表条目数与活跃 managed 数；
  - remote 隧道状态；
  - skill 安装状态（`~/.agents/skills/<name>/SKILL.md` 是否存在且含 abw 标记）。
- `abx status [--json]`：摘要（state 时间/数量、sidecar 时间、managed session 数、最后注入时间（watcher 可写一个 `~/.cache/abx/watch-state.json`）、remote 状态）。
- 验收：对 fake 文件环境运行 doctor 断言 JSON 结构；不因单项失败而 panic。

**M5 实施备注（已交付）**

- `remote` 模块：`RemoteEndpoint::resolve` 合并 `--host/--port` 与 `[remote]` 配置 / `ABX_REMOTE_HOST` / `ABX_REMOTE_PORT`；`ssh_args` 构造 `BatchMode=yes`、`ExitOnForwardFailure=yes`、`ServerAliveInterval=15`、`ServerAliveCountMax=3`、`-N -R 127.0.0.1:<port>:127.0.0.1:<port> <host>`，`watch_loop_script` 包一层 `while true; ...; sleep 3; done`；`RealSpawner` 用 `setsid sh -c` 启动看护进程并把输出追加到 `~/.cache/abx/remote-<port>.log`（0600），pid 以 JSON `{pid,host}` 写入 `remote-<port>.pid`（0600）。`abx remote up` 先查 pid 存活（已在运行直接返回已有 pid），再用 `probe_local_port`（TCP 1.5s）探测本机端口，不可连时报错提示 `chrome://inspect/#remote-debugging` 且不 spawn；`status [--json]` 输出 `{pid,running,host,port,logPath,pidPath}`；`down` 对进程组 `kill -TERM -<pid>`（必要时 `-KILL`）并删 pid 文件；`setup <ssh-host> [--dry-run]` 先通过 ssh 检查 `node --version && npm --version`（解析主版本 >= 22，否则报错不继续），再 `npm install -g abx-cli && abx init --as sink`；`uninstall <ssh-host>` 远端执行 `abx uninstall`。探针/启动器/进程控制均以 trait 注入 mock 测试。
- `abw skill install|uninstall`：由 `abw` 入口拦截处理，接入 `abx::skill`，支持 `--force`、`--dry-run`；`abx skill show` 仅输出 abx 自身 skill。安装校验 frontmatter，内容未变化时跳过备份写入；uninstall 有备份时恢复最新 `SKILL.md.bak.*`，无备份时仅删除带托管标记的文件，非托管文件保留提示。
- `doctor` 模块：检查项 `config`、`agent-browser`（路径+版本，缺失为 fail）、`agentcookie`（解析托管/`ABX_AGENTCOOKIE` 并跑 `--version`）、`sidecar`（行数+mtime）、`state`（cookie 数+mtime，解析失败 fail）、`registry`（条目与可注入 managed 数）、`service`（macOS LaunchAgent `launchctl print`；Linux 三个 systemd user 单元 `is-active` 汇总）、`port`（Linux 初始化后探测 relay 监听端口）、`remote`、`skill`（含 `abx 扩展` 标记）；`config::load_lenient` 在配置损坏时退回默认并记入 config fail；输出 JSON envelope `{ok,data:{checks:[{name,status,detail}]}}`，存在 fail 时退出码 1，单项失败不影响其余检查。
- `status` 模块：`abx status [--json]` 汇总 `state`（存在性、mtime、cookie 数）、`sidecar`（存在性、mtime、行数）、`registry`（总条目、活跃 managed）、`lastInject`（watcher 每次非 dry-run 且实际注入后写 `~/.cache/abx/watch-state.json`：`{lastInjectAt,sessions,cookies}`）、`remote` 状态、`skill` 安装状态。`System` trait 增加默认方法 `modified(path)` 返回 mtime（Unix 秒）。
- 测试：新增 `abx` 单元测试至 83 个（remote 10、doctor 3、status 2）与 6 个 CLI 集成测试（skill dry-run/force 备份/uninstall 恢复、自定义 skill 名、remote status/setup dry-run/down、remote up 端口未监听报错、doctor JSON 结构、status JSON/文本摘要）；`cargo test --workspace` 共 170 个（abx-core 57、abx 单元 83、CLI 集成 30）。
- 限制：真实 ssh 隧道（Mac + n37）与 `remote setup` 实际远端安装无法在本机验证，由 mock/参数单测覆盖；`abw --remote` 已迁移为原生 `--cdp`。

### M6 — 文档、打包验证、端到端（已完成）

- 更新 `README.md`：安装（`npm install -g abx-cli`、`abx init`、Mac/Linux 角色说明）、快速开始（Mac source + n37 sink：`abx init`、`abx remote setup`、`abw` 用法、`abw --cdp`）、排错。
- `docs/DESIGN.md` 或扩展 `docs/PRD.md` 中的"已实现契约"章节（PRD 目前是草案，实现完成后把状态改成已实现并同步差异）。
- 验收 `scripts/publish-npm.sh` 的 `--dry-run`（可用假 dist 目录）和 npm 包结构检查（`npm pack --dry-run`）。
- 在真实环境（n37 + Mac）跑一次端到端：Mac Chrome → agentcookie source → n37 relay → sink → `abx sync`/`abx watch` → `abw` 启动 session 已登录；`abx remote up` + `abw --remote` 可用（历史；现用 `abw --cdp`）。
- 补全 ADR（例如 sidecar 读取、注册表格式、npm 发布方案），确保与代码一致。

---

**M6 实施备注（已交付）**

- 文档：重写 `README.md`（安装、原理图、Mac source + n37 sink 快速开始、角色表、命令速查、配置与环境变量、排错、本地开发）；新增 `docs/DESIGN.md`（模块结构、路径权限、关键契约、与 PRD 草案差异、真机端到端 9 步清单、已知限制）；`docs/PRD.md` 状态改为已实现、同步 CLI 总览（`--sink-url`、`skill uninstall --dry-run`）与 §10.1 决策结论；新增 ADR 0007。
- 契约补齐：`abw skill uninstall` 支持 `--dry-run`（不删文件、输出 `[dry-run]` 前缀），并加 CLI 集成测试。
- 打包验证：`cd npm/abx-cli && npm pack --dry-run --json` 通过（包含 `bin/abx.js`、`bin/abw.js`、`lib/run.js`、`package.json`，共 4 个文件）；构造 4 平台假 dist 运行 `bash scripts/publish-npm.sh 0.1.0 <dist> --dry-run` 通过（4 个平台子包 + 主包 `abx-cli` 均输出 dry-run 成功，退出码 0）。
- 测试：`cargo test --workspace` 共 171 个（abx-core 57、abx 单元 83、CLI 集成 31）；fmt / clippy `-D warnings` / rustdoc `-D warnings` 全绿。
- 限制：真实环境（Mac Chrome → agentcookie source → n37 relay/sink → `abx sync`/`abx watch` → `abw` 已登录，以及 `abx remote up` + `abw --remote`）与真实 agentcookie GitHub Release 下载无法在当前无对应设备/网络的 WSL2 环境执行，验收步骤已写入 `docs/DESIGN.md` §5 待有网真机复核。

## 4. 关键技术参考资料（已实测/原型验证过的事实）

> 这些是 TS 原型（devkit `packages/abk`）与 n37/Mac 实测结论，Rust 实现可直接沿用；实现前可再核实版本变化。

1. **agent-browser CLI 行为（0.45.x，n37 实测）**
   - Rust 原生 CLI；npm 包无 lib 导出，只有 `bin/agent-browser.js` 启动器。只能 spawn 二进制。
   - `state save` JSON 格式：`{"cookies":[{name,value,domain,path,expires(-1 或 unix 秒),size,httpOnly,secure,session,sameSite?}],"origins":[]}`；前导点 domain 可被 state 加载保留为域 cookie；session cookie `expires:-1`。
   - `--state <path>` 放在命令前，对 `session list` 等也接受。**state 只在浏览器首次启动时加载**；改写 state 后对已运行 session 再调用不会重新加载（`launched:false`），所以 watch 需要 CDP。
   - `--cdp` 接受端口 `9222`、URL 或 `node://[<hub>/]<id>[:port]`，**不接受** `127.0.0.1:9222`（报 Invalid CDP value）；`--pin-tab` 可在 `--cdp` 下用。
   - `agent-browser session list --json` → `{"success":true,"data":{"sessions":["name"]}}`；`agent-browser --session <name> --json get cdp-url` → `{"success":true,"data":{"cdpUrl":"ws://127.0.0.1:<port>/devtools/browser/..."}}`。
   - `--scope worktree` 属于 `agent-browser session id --scope worktree` 的参数，不是全局开关；`abw --session-scope <worktree|cwd|git-root|off>`（或 `ABX_SESSION_SCOPE=<scope>`，CLI 优先）开启后自动调用 `agent-browser session id --scope <scope> --prefix abw-<scope>` 并注入 `--session <id>`（显式 `--session` / `AGENT_BROWSER_SESSION` 优先）。
   - 官方 skill：npm 包内 `skills/agent-browser/SKILL.md`（discovery stub，随包发布）+ `skill-data/`；`agent-browser skills get core` / `skills path` 可动态取与版本匹配的正文；当前机器全局位于 `~/.agents/skills/agent-browser/SKILL.md`。
2. **agentcookie**
   - Go 二进制，v1.11.0，MIT，无 npm 包；官方发布 Apple Developer ID 签名二进制。
   - Mac：`agentcookie source --watch --pull-listen 127.0.0.1:9998 --skip-local-storage`（**必须保留 `--skip-local-storage`**，否则 localStorage 巨大导致 POST 超时/退避）。
   - n37 sink 配置已实测：`live_cdp.enabled: false`、`skip_chrome_sqlite: true`；只落 sidecar `~/.agentcookie/cookies-plain.db`。`agentcookie-chrome.service` 已禁用，不安常驻 Chrome。
   - 官方 CLI 消费接口：`agentcookie cookies --domain <d> [--json]`；`abx agentcookie ...` 应原样透传。
3. **sidecar `cookies-plain.db` schema**（n37 实测，1871 行）：表 `cookies`，列含 `creation_utc, host_key, top_frame_site_key, name, value, encrypted_value, path, expires_utc, is_secure, is_httponly, last_access_utc, has_expires, is_persistent, priority, samesite, source_scheme, source_port, last_update_utc, source_type, has_cross_site_ancestor`。`expires_utc` 是 Chrome 1601 微秒大整数（`13476619201693726` 级别），直接 SELECT 成 i64 会溢出 → `CAST(... AS TEXT)` 读出再解析。`samesite` 实际分布 -1/0/1/2；`value` 以 `agc1:` 开头为 sealed（需跳过）；`encrypted_value` 当前均空。
4. **CDP 注入规则**：浏览器级 WebSocket 上发 `Storage.setCookies`；每 500 条分块、单块超时 15s；`__Host-` 强制 secure/path=/ 去 domain；前导点 domain 才写 `domain`；SameSite=None 非 Secure 降级 Lax；只增/覆盖不删。
5. **n37 现状（参考）**：n37 内网地址（略），Home 实际 `/data00/home/yinhangfeng`（`/home/yinhangfeng` 软链）；systemd `--user` 可用；`~/.local/bin` 在 PATH；有 Node 24.16.0 / agent-browser 0.45.0 在 `~/.nvm/versions/node/v24.16.0/bin`；Mac→n37 可直连 IP 任意端口与 22 端口，n37→Mac 不通。旧的 agentcookie source LaunchAgent 与 relay 正在运行（原型脚本），新 `abx` 落地后由用户决定是否替换。
6. **npm**：裸名 `abx`、`abw` 已被 npm 占位包占用（`abx@0.0.0`、`abw@1.0.0`），主包名用 `abx-cli`；平台子包命名 `abx-cli-<platform>`（见 `npm/abx-cli` 与 `scripts/publish-npm.sh`）。本地 npm 未登录，发布通过 GitHub Actions + `NPM_TOKEN`。

---

## 5. 依赖建议（按阶段加入，加入前检查 crate 版本/许可证与 deny.toml 白名单）

| 用途 | crate | 备注 |
| --- | --- | --- |
| CLI | `clap`（已加入，derive/env/wrap_help） | `abw` 可手写参数解析以保真透传，`abx` 用 clap |
| 错误 | `anyhow`、`thiserror`（已声明） | core 用 thiserror，bin 用 anyhow |
| 序列化 | `serde`、`serde_json`、`toml`（已声明前两个） | |
| 异步 | `tokio`（已声明，features: rt-multi-thread/macros/signal/net/time/process） | |
| SQLite | `rusqlite`（`bundled` feature） | 避免系统 sqlite 依赖；只读打开 |
| WebSocket / HTTP | `tokio-tungstenite`、`futures-util`；`reqwest`（rustls）或 `ureq` | `reqwest` 仅用于下载 agentcookie 与 `/json/version` |
| 哈希 / 目录 | `sha2`、`directories`（或 `etcetera`） | |
| 时间 | `time`（或 `chrono`） | `SystemTime` + Unix 秒即可；JSON 时间戳用 u64 |
| 其他 | `which`（解析 PATH 二进制）、`nix`（unix 进程组信号，cfg(unix)）、`tempfile`（dev） | |
| 测试 | `assert_cmd`、`predicates`、`insta`、`tempfile` | 可放 `[dev-dependencies]` |

---

## 6. 测试与 fixtures 指南

- **fake sidecar**：测试里用 `rusqlite` 建临时 `cookies-plain.db`（列结构与真实一致，见 §4.3），插入若干行覆盖：普通/域 cookie、前导点、`__Host-`、过期、session（has_expires=0）、sealed `agc1:`、大整数 `expires_utc`、>3000 条（测上限时可放入 3005 条但要注意速度，可用 transaction 批量插入）。
- **fake agent-browser**：在临时目录写一个可执行 shell 脚本（`#!/bin/sh`，把 `"$@"` 追加到文件后按场景输出 JSON 或退出码），通过 `ABX_AGENT_BROWSER` 指向它；用于测 `abw` 参数拼装与退出码透传、watcher 的 `session list` / `get cdp-url`。
- **fake CDP**：用 `tokio::net::TcpListener` + `tokio_tungstenite::accept_async` 写一个最小 WebSocket 服务端，记录收到的 `Storage.setCookies` 请求并回 `{id, result:{}}` 或 `{id, error:{...}}`，验证分块 / 错误 / 超时（用短 timeout 测试）。
- **fake relay target**：本地 echo server（`tokio::net::TcpListener`）验证双工转发；对不可达 target 验证 relay 存活。
- **进程/systemd 调用**：抽成 trait/闭包注入，单测不实际跑 `systemctl`/`launchctl`/`ssh`；真实验证放在 M6 手工端到端清单中。
- 测试里可用 `unwrap`/`expect`/`panic!`（`clippy.toml` 已豁免），但不要让 `#[cfg(test)]` 之外出现。
- 所有 `--json` 输出建议用 `insta` 快照或字段断言，确保 envelope 稳定。

---

## 7. 每个任务的交付清单（Definition of Done）

- [ ] 代码实现符合 `AGENTS.md`（无 `unwrap`/`expect` 在生产路径、无 `unsafe`、`#[expect]` 带 reason）。
- [ ] 新增纯逻辑在 `abx-core` 有单测；IO/CLI 行为在 `crates/abx/tests/` 或模块测试有覆盖。
- [ ] `just check`（或 fmt/clippy/doc/test 等价链）全部通过。
- [ ] 用户可见行为（CLI 参数、JSON 字段、文件路径）与 `docs/PRD.md` 一致；有新增/变更则同步更新 PRD 或 ADR。
- [ ] 提交信息符合 Conventional Commits；一个 PR 聚焦一个里程碑/任务组；PR 描述列出验证命令与结果。
- [ ] 没有提交 `target/`、个人镜像配置或敏感信息（cookie、token、密钥）。

---

## 8. 实现顺序建议（最小依赖链）

1. **M1.1 → M1.2 → M1.3**（先纯逻辑 + sync + relay，能被独立验证）
2. **M2.1 → M2.2 → M2.3**（注册表 → CDP → watch）
3. **M3**（abw 依赖 M1 的 state 与 M2 的注册表）
4. **M4**（agentcookie 包装/下载 → init/uninstall；init 依赖 M1–M3 的命令已存在）
5. **M5**（remote → skill → doctor/status）
6. **M6**（文档、npm dry-run、端到端）

## 9. 待确认/可调整的实现选择

- 是否在 `abx init` 时顺带引导安装 `agent-browser`（`npm i -g agent-browser`）：当前计划为「`abw` 缺失时报错并给出安装提示」，不自动执行 npm 安装。
- 配置文件格式定为 TOML（PRD F11）。
- watcher 注入策略定为「sidecar 变化时对 managed session 全量重发 state cookies（`Storage.setCookies` 只增/覆盖）」，不做跨轮 diff；如后续有性能需要再做增量。
- `abx remote setup <host>` 的远端安装命令：通过 SSH 执行 npm 安装 abx（`npm install -g abx-cli` 或配置的 registry），远端缺 `node>=22` / `npm` 时**直接报错**，不自动装 node；不通过 SCP 复制本地文件。
- `abx init` 是否自动完成 agentcookie 配对（sink URL / shared_secret）：当前默认为不自动生成密钥，缺失时提示用户手动提供或用 `abx agentcookie` 原生命令完成。

---

## 7. v0.2 节点网络（已交付基础）

- [x] `abx-core`：`[node]` 配置（`id`/`listen`/`advertise`/`hub`/`token`，`ABX_NODE_*` 覆盖）与 `NodeMessage` 协议模型。
- [x] `abx`：`tunnel` 模块（TCP JSON 行控制协议 + 裸字节转发；节点注册/发现/直连/中继）+ 单元测试（直连、不可达回退中继、token 拒绝、本地转发）。
- [x] CLI：`abx hub`、`abx node`、`abx connect [--once]`。
- [x] `abw --cdp node://<id>[:port]`：常驻本地转发 + 改写为原生 `--cdp`（external）。
- [x] `abx init --as hub|node`：合并 `[node]` 配置、安装 LaunchAgent/systemd 常驻服务；`uninstall` 清理。
- [x] `abx doctor` / `abx status` 节点配置检查与展示。
- [x] 文档（README / DESIGN）更新与本地校验链。
- [x] Mac ↔ win11 真机验证（hub/node/connect/中继）。
- 后续方向（未开始）：agentcookie source/sink 对称化（Linux source → Mac sink、同节点多角色）；push 成功事件直接触发 watch 注入（轮询仅低频兜底）；本地 agent-source → 本机 abw 同步；多 endpoint/profile/domain 隔离与 ACL；可选 SSH bootstrap 自动安装另一节点。


### v0.2 节点网络审查加固（2026-12-20）

- [x] 默认暴露面：`DEFAULT_NODE_LISTEN=127.0.0.1:7940`、非回环启动告警、并发连接上限 256、每节点中继并发上限 256、鉴权失败按 IP 限速（60s/10 次→封禁 30s）。
- [x] 端口白名单：`[node].allowed_ports` + `remote.port`；目标节点与 hub 双侧校验；`RelayOpen`/`Connect`/`RelayRequest` 拒绝端口 0。
- [x] advertise 校验（host:port、端口非 0、字符集限制）；`RelayJoin` 绑定 `node_id` 且校验 `target_node`；`stream_id` 随机化；`pending_relays` 全路径清理 + 节点离线立即失败挂起中继。
- [x] 心跳（Ping/Pong 10s/35s）、`RelayFailed` 快速失败、本地 connect 2s 超时、重连指数退避+抖动、hub 优雅关闭通知。
- [x] 常量时间 token 比较；解析错误不回显原始行；`copy_bidirectional` 错误传播（`--once` 失败非 0）；`abw` 转发线程启动超时不残留循环。
- [x] 模块拆分：`tunnel/{mod,hub,node,client,tests}.rs`；CLI 节点命令公共辅助去重。
- [x] 配套：macOS `~/.abx` 日志目录；旧配置补 managed 标记；`init --as hub` 清空旧 hub；`abw --cdp node://` 参数冲突互斥（退出码 2）；`NodeSpec` 收紧；`connect` 默认 `127.0.0.1:0`；doctor 缺 hub 提示；`abw` 测试 env 清理。
- [x] 回归测试：全路径鉴权拒绝、鉴权限速、advertise 校验、畸形/超长输入、白名单拒绝、快速失败、中继身份校验、Ping/Pong、并发/半关闭、转发线程、hub 重启重连、`abw --cdp node://` CLI 端到端、NodeSpec 反例、init macOS 日志目录/旧配置标记/hub 角色、doctor 缺 hub 提示。测试总数 209（abx-core 61、abx 单元 111、CLI 集成 37）。
- [x] 文档同步：新增 ADR 0008，更新 PRD（F3/F11/F12/CLI 总览/非功能）、README、DESIGN §3.11–3.12、DEV_PLAN。

### v0.2.0-alpha.23 cookie watcher 与 pull（2026-12-24）

- [x] source 变化检测改为 `notify` 监听 Cookies 父目录（`Cookies`/`-wal`/`-journal`/`-shm`），500ms debounce、30 秒最小推送间隔、30 秒 baseline、每目标 30s→60s→…→30m 退避、watcher 失败降级 3 秒轮询。
- [x] 启动立即 export + push；export 前后各取 DB 签名，导出期间再变化设置 `retry_export`；非 source 节点不启动 watcher。
- [x] sink 主动补拉：hub 能力 `cookie_refresh_v1`、`CookieRefresh` / `CookieRefreshRequest` / `CookieRefreshOk` / `CookieRefreshFailed` 控制面，复用 9998 push 与加密/ACK。
- [x] `abx cookie pull --node <source-uid> [--hub] [--no-sync] [--json]`；成功后更新 `meta.generatedAt` 并重建 state。
- [x] `abw --state/--profile node:<uid>` 按 `ABX_COOKIE_MAX_AGE_SECS`（默认 120 秒）自动补拉，3 秒超时，`--strict-cookie-sync` 失败退出 1；未配置 hub 时跳过；不新增 `--fresh`。
- [x] `HubInfoOk` / `Register` 增加 `#[serde(default)] capabilities`，不升 `NODE_PROTOCOL_VERSION`；旧 hub/source/sink 兼容。
- [x] `CookieSourceStatus` 增加 `snapshot_at` / `cookies`；`abw cookie-sources` / `abx status` 展示。
- [x] 测试：协议 roundtrip/旧字段兼容、hub 路由成功/失败、peer uid/显示名匹配、TTL/meta、CLI help；全量 `cargo test --workspace`。
- [x] 文档：ADR 0027 / 0028，README / DESIGN / PRD / SKILL。

### v0.2.0-alpha.24 review 修复（2026-12-24）

- [x] P1：`deny.toml` 允许 `notify 8.x` 的 `CC0-1.0`，恢复 CI 的 `cargo deny check`。
- [x] watcher：baseline/fallback 统一受 30 秒最小推送间隔约束；运行中每 5 分钟重建，baseline 发现“DB 已变但无事件”时立即重建；事件文件名大小写不敏感并接受父目录事件；fs 通道改为有界 `mpsc`，风暴时丢弃多余通知。
- [x] DB 签名加入首尾各 4 KiB 采样哈希，兜住同尺寸同 mtime 的内容改写。
- [x] 能力声明：只有 `cookie_sync=source` 且 worker 已启动的节点才在 `Register` 声明 `cookie_refresh_v1`；每次重连重新计算。
- [x] pull 控制面：同 target 在途请求原子合并；`CookieRefresh` 增加 `sent_at` + `nonce`，hub 校验 ±120 秒时效与 5 分钟 nonce 去重。
- [x] `ABX_COOKIE_MAX_AGE_SECS` 按 `u64` 解析，负数/非数字/溢出回落 120 秒；`abw` 改用 `refresh_if_stale`，不再重复判断 TTL。
- [x] pull 不再强制重导：refresh 绕过节流但复用 export 缓存（`force_all=false`）；`CookieRefreshOk` 后先确认 sidecar 存在再更新 `meta.generatedAt`。
- [x] P3：移除 pending 匹配的 `unreachable!()`；`CookieRefreshFailed` 透传；节点选择器歧义报错；`Target` Debug 脱敏 token；CLI `--node` 空值即参数错误、`status` 时间改 UTC；启动顺序改为先注册 watcher 再首推。
- [x] 测试：357 项全绿（abx lib 184、bin 2、CLI 89、abx-core 80、uid 边界 2）；新增 nonce 重放、事件过滤、签名同尺寸变更、动态能力、TTL 非法值、CLI 空选择器/错误 envelope、退避 7 档断言。
- [x] 文档：README / DESIGN / PRD / ADR 0027 / 0028 / SKILL 同步。
- [x] Win11（WSL）同 commit 双端验证：fmt/clippy/test/nextest/typos/taplo/`cargo deny check`。
- [x] 打 tag `v0.2.0-alpha.24`、发布并校验 npm/GitHub Release/crates.io。

### v0.2.0-alpha.25 init 不再安装 abw（2026-12-24）

- [x] `abx init` 只安装 skill，不再复制或软链 `~/.local/bin/abw`；`abw` 与 `abx` 统一由安装渠道提供。
- [x] 删除仅供旧安装逻辑使用的 `ensure_abw_installed` / `install_abw_link` 及 `System::{copy_file, read_link, symlink_if_absent}`。
- [x] 新增 `init_does_not_touch_local_abw`；全量测试 356 项全绿（abx lib 183、bin 2、CLI 89、abx-core 80、uid 边界 2）。
- [x] 文档：DESIGN 移除 `~/.local/bin/abw` 条目，DEV_PLAN 同步。
- [x] 打 tag `v0.2.0-alpha.25`、发布并校验 npm/GitHub Release/crates.io。

### v0.2.0-alpha.26 节点说明（2026-12-25）

- [x] `[node].description` 随 `Enroll` / `Register` 同步到 hub 注册表；离线节点保留最后一次说明，hub 自身说明从配置实时读取。
- [x] 新增 `abx init --description`、`abx node describe [<TEXT>] [--clear]`；说明限制 200 个 Unicode 字符、禁止控制字符，写配置后重启本机服务广播。
- [x] `abw nodes` 增加 `DESCRIPTION` 列与 JSON `description`；`abx hub pending` / `abx hub nodes` / `abx status` 展示说明。
- [x] 不提升 `NODE_PROTOCOL_VERSION`；旧节点缺字段为空、新字段对旧端忽略。
- [x] 测试：全量 358 项全绿（abx-core 81、abx lib 184、bin 2、CLI 89、uid 边界 2）；新增配置校验、注册表说明更新与 `abw nodes` 端到端断言。
- [x] 文档：README / DESIGN / SKILL / DEV_PLAN 同步。
- [x] 打 tag `v0.2.0-alpha.26`、发布并校验 npm/GitHub Release/crates.io（npm `alpha` 指向 alpha.26，四平台子包可见；linux-x64 产物 sha256 与 `abx/abw --version` 校验通过）。


### v0.2.0-alpha.27 内置 Chrome Cookie 读取与钥匙串授权（2026-12-29）

- [x] 内置 `chrome_cookie` 模块（SQLite 只读 + Chrome v10 解密 + DBSC 过滤 + `/usr/bin/security` 钥匙串授权/partition/重复条目合并），移除外部 `agentcookie` 二进制、下载校验、透传与 `ABX_AGENTCOOKIE*` 环境变量（设置时告警忽略）。
- [x] 新增 `abx cookie setup-keychain` 与旧 `abx agentcookie setup` / `wizard set-keychain-access` 弃用别名；分区授权失败回写 `needs_authorization`/`error`，密码脱敏，平台/非交互退出码覆盖。
- [x] 单条 Cookie 解密失败跳过并告警；SQLite 列 NULL 防御；DBSC host 尾部点号/单段 TLD 修正；source 状态读改写加锁；真实非 GUI `security` 退出码 36 归类 `Locked`。
- [x] `abx doctor`/`status`/`init`/systemd 模板与文档同步；ADR 0029 记录。
- [x] 测试：全量 382 项全绿（abx-core 81、abx lib 204、bin 2、CLI 93、uid 边界 2）；Mac 真机全量测试、真实钥匙串/Chrome 导出（39 条）与暂停状态验证通过。
- [x] 打 tag `v0.2.0-alpha.27`、发布并校验 npm/GitHub Release/crates.io（npm `alpha` 指向 alpha.27，四平台子包可见；linux-x64 产物 sha256 与 `abx/abw --version` 校验通过）。

### v0.2.0 正式版（2026-12-29）

- [x] 基于 `v0.2.0-alpha.27` 发布首个正式版：根 `Cargo.toml`、`crates/abx/Cargo.toml`、`Cargo.lock`、README 与 npm 发布说明同步到 `0.2.0`。
- [x] 全量校验 `just check` 通过（382 项测试：abx-core 81、abx lib 204、bin 2、CLI 93、uid 边界 2）。
- [x] 打 tag `v0.2.0`、发布并校验 npm `latest`/GitHub Release/crates.io（npm `latest` 指向 0.2.0、四平台子包可见；GitHub Release 为正式版且含 8 个资产；linux-x64 产物 sha256 与 `abx/abw --version` 校验通过）。

### v0.3.0 Linux Chrome Cookie source（2026-12-30）

- [x] Linux 可作为 Chrome Cookie source：支持 `$XDG_CONFIG_HOME/google-chrome/Default/Cookies`（默认 `~/.config`）、`v10`/basic（`peanuts`）与 `v11`（Secret Service）解密、DBSC 过滤；Linux node 默认仍为 sink，需显式 `--cookie-sync source`。
- [x] Secret Service 读取增加 10 秒总超时与 zbus 方法超时，`ServiceUnknown`/`NameHasNoOwner` 映射为不可用；`chrome`/`chromium` 条目选择兜底并排除 `Control` 标签。
- [x] Linux `needs_authorization` 不暂停后台，keyring 解锁后按事件/baseline 自动恢复；`doctor`/CLI/内置 skill/README/PRD/DESIGN/ADR 0030 同步。
- [x] 全量 `just check` 通过（398 项测试：abx-core 81、abx lib 220、abx bin 2、CLI 集成 93、uid 边界 2）。
- [x] 打 tag `v0.3.0`、发布并校验 npm/GitHub Release/crates.io（npm `latest` 指向 0.3.0、四平台子包可见；GitHub Release 为正式版且含 8 个资产；crates.io 两包 0.3.0 可见；linux-x64 产物 sha256 与 `abx/abw --version` 校验通过）。

### v0.3.1 npm 包页 README 修复（2026-12-30）

- [x] `scripts/publish-npm.sh` 在平台子包与主包临时目录中复制根目录 `README.md`；根 README 的文档链接改为 GitHub 绝对地址，避免 npm 包页链接失效。
- [x] 临时产物 dry-run 确认 5 个 npm 包均包含 `README.md`（约 26.2 kB）。
- [x] 全量 `just check` 通过（398 项测试：abx-core 81、abx lib 220、abx bin 2、CLI 集成 93、uid 边界 2）。
- [x] 打 tag `v0.3.1`、发布并校验 npm/GitHub Release/crates.io（npm `latest` 指向 0.3.1、四平台子包可见，顶层 readme 18799 字符且主包 tarball 含 `README.md`；GitHub Release 为正式版且含 8 个资产；crates.io 两包 0.3.1 可见；linux-x64 产物 sha256 与 `abx/abw --version` 校验通过）。
