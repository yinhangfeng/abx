# 0002. M1：配置优先级、sidecar 读取与 storageState 生成、`abx relay`

- 状态：已接受
- 日期：2026-12-19
- 相关：`docs/PRD.md`（F4 / F7 / F11）、`docs/DEV_PLAN.md`（M1）、`crates/abx-core/src/{config,state,paths,net}.rs`、`crates/abx/src/{config,sync,relay}.rs`

## 背景

M1 需要落地配置模型、sidecar → storageState 的纯逻辑与 IO、以及 `abx relay` 的 TCP 转发。这里记录实施中定下的契约，避免后续里程碑（watch / abw / init）各自为政。

## 决策

1. **配置（TOML）**：`Config` 所有字段带默认值（`#[serde(default)]`），未知字段忽略以向前兼容。优先级为 CLI 参数 > 环境变量 > 配置文件 > 默认值；`abx-core::config::Config::apply_env` 负责 env 覆盖（纯函数，查找函数注入），`abx::config::load_from` 负责合并配置文件覆盖的 `state_path` / `sidecar_db`（支持 `~/` 展开）。
   - 环境变量：`ABX_STATE_PATH`、`ABX_SIDECAR_DB`、`ABX_AGENT_BROWSER`、`ABX_REMOTE_HOST`、`ABX_REMOTE_PORT`，以及额外提供的 `ABX_WATCH_INTERVAL_MS`、`ABX_RELAY_LISTEN`、`ABX_RELAY_TARGET`。
   - 域过滤：`exact`（`example.com`）只匹配同名 host（忽略大小写与 host_key 前导点）；`.example.com` 与 `%.example.com` 匹配 `example.com` 及其子域（后缀匹配，`evil-example.com` 不命中）；blocklist 优先，allowlist 为空表示全放行。规则在配置解析阶段即校验。
2. **sidecar 读取**：用 `rusqlite`（`bundled`）只读打开，SQL 中把 `expires_utc` / `last_access_utc` 用 `CAST(... AS TEXT)` 读出，`abx-core::SidecarRow` 以字符串承载，再用 `i128` 解析与换算（`micros.div_euclid(1_000_000) - 11_644_473_600`）。逐行映射 `row_to_state_cookie` 与批量 `build_state` 都是 `abx-core` 的纯函数，IO 只在 `abx::sync`。
3. **state 写入**：`write_atomic` 在同目录写临时文件（Unix 0600）→ `fsync` → rename；目录设为 0700。是否重建只比较 `state mtime >= sidecar mtime`（`--force` 跳过比较）；sidecar 不存在不算错误（`rebuilt:false, stats:null`）。`StateBuildStats.bytes` 为序列化后的 state JSON 字节数。
4. **relay**：`abx-core::net::parse_host_port` 解析 `host:port`、裸端口（默认 `127.0.0.1`）与 `[ipv6]:port`，非法输入退出码 2；再用 tokio `lookup_host` 解析地址。`relay::serve` 每入站连接 `tokio::spawn` 独立任务，连接目标或转发失败只记日志关闭该连接；SIGINT/SIGTERM 优雅退出。默认 `127.0.0.1:9999 → 127.0.0.1:9999`。
5. **统一输出**：`--json` 时 stdout 只有一个 JSON 对象：成功 `{ "ok": true, "data": ... }`，失败 `{ "ok": false, "error": "..." }` 且退出码 1。`abx sync --json` 的 `data` 为 `{ statePath, sidecarDb, rebuilt, stats }`（camelCase）。
6. **依赖**：新增 `toml = "1"`、`rusqlite = { version = "0.44", features = ["bundled"] }`、`anyhow`、`tempfile`（dev），`tokio` 增加 `io-util` feature。`crates/abx` 增加 `src/lib.rs`，让 bin 与集成测试共用模块。

## 后果

- 正面：sidecar 解析的边界（大整数时间戳、sealed、过期、SameSite 降级）全部在 `abx-core` 有单测；后续 `watch` 可直接复用 `sync()` 与 `build_state`。
- 负面：`rusqlite` 的 `bundled` 需要本机有 C 编译器（构建期）；`abx` 拆出 lib 后多了一个编译目标。
