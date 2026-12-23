# ADR 0026：`abw` 删除 `--remote` / `--node`，节点 Chrome 改用 `--cdp node://...`，并停止自动注入 `--pin-tab`

- 状态：已接受
- 日期：2026-12-23

## 背景

`abw` 长期有两套自己的外部 Chrome 目标选项：

- `--remote [port|host:port]`：最初（`7e077e1`）用于连接 Mac 上的 Chrome，后来（`5e899bc`）
  收窄为“本机已运行的 Chrome”，但名字与“远程”语义仍然冲突；它还绕过节点鉴权/allowlist，
  并默认追加 `--pin-tab`。
- `--node [<hub>/]<id>[:port]`：经 abx 节点网络连接远端节点 Chrome，为 session 维护常驻本地
  转发器，属于另一套分类维度。

两者与 agent-browser 原生的 `--cdp <port|url>` / `--auto-connect` 并列后，命令面出现三个问题：

1. **不对称**：`--node` 是“经节点网络”，`--remote` 是“本机端口”，名字却像同一组；`--remote`
   接受 `host:port` 时又与帮助里的“本机”矛盾。
2. **重复包装**：`--remote` 相对原生 `--cdp` 只多做了默认端口、本机 loopback 的
   `DevToolsActivePort` 升级和自动 `--pin-tab`，其中只有 ws 升级有实质价值；本机 Chrome 完全
   可以用原生 `--cdp` 直连。
3. **tab 策略被强加**：`--remote` / `--node` 自动追加 `--pin-tab`，且旧实现只检查
   `--pin-tab`、不检查 `--no-pin-tab`，用户显式关闭也会被 wrapper 再加回来。是否固定 tab 是
   使用者的浏览器策略，不应由 wrapper 决定。

## 决策

### 1. 删除 `--remote` 与 `--node`

- `--remote` / `--remote=...` 出现即退出 2，提示迁移到 `--cdp <port>`（需要固定 tab 时自行加
  `--pin-tab`）或 `--auto-connect`。
- `--node` / `--node=...` 出现即退出 2，提示迁移到 `--cdp node://<hub>/<id>[:port]`。
- `--` 之后仍原样透传，不做迁移拦截。

### 2. 节点 Chrome 统一走 `--cdp node://[<hub>/]<id>[:port]`

- `node://` 是保留 scheme，不会与合法的 `host:port` 撞车；`node:9222` 仍可能是“主机 node 的
  9222 端口”，因此不能作为节点选择器。
- 只有 `node://` 前缀被 `abw` 消费：解析 hub / 节点 / 端口，建立或复用 session 级常驻本地
  转发器（ADR 0023），改写成 `--cdp 127.0.0.1:<本地端口>` 或
  `--cdp ws://127.0.0.1:<本地端口><path>`。
- 其他 `--cdp` 值（端口、`http(s)://`、`ws(s)://`）原样透传。
- `--cdp node://...` 只能出现一次，且不能与另一个 `--cdp`、`--auto-connect`、Cookie 参数或
  显式 `--state` 同用。

### 3. 不再自动注入 `--pin-tab`

- `--pin-tab` / `--no-pin-tab` 都是 agent-browser 原生选项，`abw` 原样透传，不参与任何冲突校验，
  也不因为 `--cdp` / `node://` / `--auto-connect` 而自动追加。
- 同 session 多命令共用一个 Chrome 时，固定 tab 通常仍是需要的，但由使用者显式选择：

  ```bash
  abw --cdp node://mac-1 --pin-tab --session s1 open https://example.com
  abw --cdp 9222 --pin-tab open https://example.com
  ```

### 4. 配置项 `[remote].port` 保留

它仍服务 `abx connect --remote` 与节点 `chrome_port` 的默认端口，不随 `abw --remote` 删除。

## 后果

- 命令面收敛为：本机/直连 Chrome 用原生 `--cdp` / `--auto-connect`，节点 Chrome 用
  `--cdp node://...`；不再有 `--remote` / `--node` 两套并列语义。
- 迁移是显式的：旧脚本会得到退出码 2 和迁移提示，而不是被静默改写。
- `abw` 的解析器不再需要 `RemoteSpec`、本机 `DevToolsActivePort` 探测或 `--remote` 的
  `host:port` 兼容逻辑；`prepare_node_forward` 只负责把节点目标改写成原生 `--cdp`。
- 依赖“自动 pin-tab”的旧用法需要显式加 `--pin-tab`；这是有意的行为变更。
- 相关文档、帮助、SKILL 与测试同步更新；ADR 0004 / 0008 / 0022 / 0023 / 0025 中涉及
  `--remote` / `--node` 的历史描述由本 ADR 修订。