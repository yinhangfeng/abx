# 0022：适配 Chrome 144+ 的 DevToolsActivePort 远程调试端点

- 状态：已接受
- 日期：2026-12-23
- 后续变更：`abw --remote` / `abw --node` 的入口已由 [ADR 0026](0026-abw-cdp-node-scheme.md) 收敛为 `abw --cdp node://...`；本机直连改用原生 `--cdp`，不再自动注入 `--pin-tab`。
- 相关：`crates/abx/src/chrome_debug.rs`、`crates/abx-core/src/{node.rs,wrapper.rs}`、`crates/abx/src/tunnel/{node.rs,hub.rs}`、`crates/abx/src/{bin/abw.rs,cdp.rs}`、`docs/PRD.md`、`docs/DESIGN.md`

## 背景

1. Chrome 144+ 在 `chrome://inspect/#remote-debugging` 打开的「Allow remote debugging for this browser instance」不再暴露 `GET http://127.0.0.1:<port>/json/version`（返回 404），只在 Chrome 用户数据目录写入 `DevToolsActivePort`（两行：端口、`/devtools/browser/<uuid>`），仅提供浏览器级 WebSocket 端点。
2. `abw --remote` / `abw --node` 原先只把 `--cdp <本地端口>` 交给 agent-browser，由 agent-browser 通过 `/json/version` 发现 WebSocket；在新版 Chrome 下会超时失败。
3. `--node` 的端口转发在发起端建立，目标节点的 `DevToolsActivePort` 只能由目标节点本机读取，不能靠发起端文件发现；同时 Chrome 对每个新的远程调试连接会在目标机器弹出授权确认框，这是 Chrome 自身的安全边界，不应绕过。

## 决策

1. **节点本机发现端点**：新增 `abx::chrome_debug`，解析并校验 `DevToolsActivePort`（端口必须匹配期望的 Chrome 端口，路径必须形如 `/devtools/browser/<id>` 且仅含安全字符），按平台查找 Chrome/Chrome Beta/Chrome Canary/Chromium 默认用户数据目录；支持 `ABX_CHROME_USER_DATA_DIR` 覆盖自定义用户数据目录（目录下直接包含 `DevToolsActivePort`）。文件不存在/端口不匹配/格式非法时返回 `None`，回退旧版端口行为。
2. **经由现有 ListChrome 传递端点**：`AccessProbeResult` 与 `ChromeNodeInfo` 增加向后兼容的可选字段 `chrome_ws_path`，节点在 `AccessProbe` 允许且 Chrome 端口监听时读取本机 `DevToolsActivePort` 填入；hub 本机同理。`ChromeNodeInfo` 同时补上 `node_uid` 便于发起端按稳定 uid 匹配。字段带 `serde(default)` 且 `skip_serializing_if`，不提升协议版本，旧 hub/节点缺省时按旧行为回退。
3. **abw 自动升级 WebSocket 端点**：
   - `--remote`：对本机 loopback 端点读取本地 `DevToolsActivePort`，匹配端口时把 `RemoteSpec` 升级为内部 `ChromeWs { port, path }`，展开为 `--cdp ws://127.0.0.1:<port><path> --pin-tab`。
   - `--node`：建立本地转发后，用当前 uplink 的 `ListChrome` 查询目标节点（按显示名或 uid、要求 online/allowed/chromeListening 且端口一致），有 `chrome_ws_path` 时同样展开为 `ws://127.0.0.1:<本地转发端口><path>`；查询失败/旧节点/无路径时保持 `--cdp <本地端口>` 回退。查询加 2 秒上限，避免 hub 不可达时拖慢启动。
   - 检测到新版端点时在 stderr 提示目标 Chrome 可能弹出远程调试授权框，需要用户在目标 Chrome 点击「允许」。不尝试自动点击或绕过。
4. **inject 端点兜底**：`abx inject --cdp http://<loopback>:<port>` 在 `/json/version` 不可用/非 JSON 时，用同一 `DevToolsActivePort` 读取结果回退为浏览器级 `ws://127.0.0.1:<port><path>`。
5. **文档与测试**：更新 PRD/DESIGN/README/内嵌 skill；补单测覆盖 `DevToolsActivePort` 解析、端口不匹配/非法路径、自定义用户数据目录优先级、`RemoteSpec::ChromeWs` 展开与旧对端缺字段兼容；端到端 CLI 测试使用 `ABX_CHROME_USER_DATA_DIR` 让 hub 返回路径并验证 `abw --node` 展开 `ws://` 且本地转发仍可收发。

## 备选方案与放弃原因

- **要求用户退回 `--remote-debugging-port` 启动独立 Chrome**：Chrome 136+ 对默认用户数据目录禁用该开关，用户需复制 profile 或另开 Chrome，丢失当前已登录窗口；新版 `chrome://inspect` 开关是官方支持的现有浏览器调试入口，应适配它。
- **新增独立协议请求查询 Chrome 端点**：需要扩展 hub 路由、权限与测试，而 `ListChrome` 已有完整的身份校验与 allowlist 探测语义，复用成本最低；查询失败可安全回退，仅在 `abw --node` 启动时多一次有 2 秒上限的元数据查询。
- **从发起端猜测 `/devtools/browser/<uuid>` 或直接连接根路径**：路径由 Chrome 随机生成，无法猜测；猜测失败无法区分授权弹窗与端点错误，放弃。
- **自动确认 Chrome 的远程调试弹窗**：属于 Chrome 的用户授权边界，且需要额外 Accessibility 权限；不在 CLI 中绕过，仅明确提示。

## 后果

- 正面：`abw --remote` 与 `abw --node` 在 Chrome 144+ 的新版远程调试开关下无需手工拷贝 WebSocket UUID；旧版 Chrome/旧节点仍走原端口发现；`abw nodes --json` 可见 `nodeUid` 与 `chromeWsPath` 便于排障。
- 负面 / 限制：目标 Chrome 首次/每个新连接仍需用户在弹出的授权框点击「允许」；由于查询的是配置的 `remote.port`，如果 Chrome 的 `DevToolsActivePort` 端口与配置不一致需调整 `remote.port` 或让 Chrome 使用该端口；自定义 Chrome 用户数据目录需设置 `ABX_CHROME_USER_DATA_DIR`（或使用常见默认目录）；`abw --node` 的端点探测依赖 hub 在线并额外执行一次 `ListChrome`（最多 2 秒）。
