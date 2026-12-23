# 0023：`abw --node` 使用 session 级常驻本地转发器

- 状态：已接受
- 日期：2026-12-23
- 相关：`crates/abx/src/forwarder.rs`、`crates/abx/src/lock.rs`、`crates/abx/src/tunnel/client.rs`、`crates/abx/src/bin/abw.rs`、`crates/abx-core/src/wrapper.rs`、`docs/PRD.md`、`docs/DESIGN.md`、`README.md`

## 背景

1. Chrome 144+ 对每条新的浏览器级 CDP WebSocket 连接都会在目标机器弹出一次远程调试授权确认，而不是按 `abw --session` 名称确认。
2. v0.2.0-alpha.16 的 `abw --node` 每条命令都启动一个绑定 `127.0.0.1:0` 的短命后台转发线程，命令结束进程退出后转发器消失；下一条同 session 命令拿到新的随机本地端口，agent-browser daemon 视为新 CDP 端点并重连 Chrome，于是重复弹窗/重新 `relaunched browser`。
3. `abw --remote` 在同一 session 下能复用本机 Chrome 的固定端口与 agent-browser daemon，体验应保持一致；同时不能绕过 Chrome 的用户授权边界，也不能改变节点网络的 allowlist / 一次性 grant / 凭据模型。

## 决策

1. **session 级常驻转发器**：每个有效 agent-browser session（显式 `--session` / `AGENT_BROWSER_SESSION` / 自动 `--session-scope`，缺省回退 `default`）对应一个 detached 常驻转发器子进程（隐藏子命令 `abw __forwarder <spec-file>`）。转发器只绑定 `127.0.0.1:0`，端口在该 session 生命周期内保持不变；同 session 后续命令复用同一个 loopback 端口与 `--cdp ws://127.0.0.1:<port><path>`（或端口回退）端点，agent-browser daemon 不再重连。
2. **元数据与锁**：启动规格、元数据、停止标记放在 `<cache_dir>/forwarders/`（目录 `0700`、文件 `0600`，原子写入），元数据以 `sha256(session)` 命名，记录 `pid`、`process_start`、`port`、稳定 `hub_uid`、`node_uid`、`node_selector`、`target_node`、`target_port`、`chrome_ws_path`、`abw_version`、创建/最近使用时间；不保存 token、`node_key` 等凭据。`ensure_forwarder` / close 在 per-session 文件锁（等待/陈旧阈值 10s）下执行，避免同 session 并发命令创建多个转发器；用 PID + 进程启动标识（Linux `/proc/<pid>/stat` starttime、其他平台 `ps -lstart`，并排除僵尸进程）防止 PID 复用误判，版本变化或目标变化时停止旧转发器再新建。
3. **目标匹配与复用**：命令先用当前 uplink 的 `ListChrome`（2s 超时）探测目标节点；命中 online/allowed/chromeListening 且端口一致时，要求 `node_uid` 与 `chrome_ws_path` 和元数据一致（旧节点无 uid 时比较 selector）；探测失败/节点暂时不可达时，保守复用同 hub、端口、`node_selector`/`node_uid` 匹配的存活转发器，避免 hub 抖动打断 session。首次未探测到 WebSocket 路径时按端口模式创建，后续发现路径时替换为 ws 模式。
4. **鉴权不绕过**：转发器每条新本地连接前重新调用 `config::load_for_node_client()`，按稳定 hub uid 找到当前 uplink，读取最新 token / `node_key` / 地址与目标参数，再走现有 `open_tunnel_with_identity` 与目标节点端口白名单、`chrome_access`、一次性 grant 校验；常驻子进程不持有凭据缓存。仅监听 `127.0.0.1`，沿用 256 并发连接上限。
5. **生命周期与清理**：
   - 空闲回收按“活跃本地连接数为 0 持续 TTL”计算（默认 3600s，`ABX_FORWARD_IDLE_SECS` 可覆盖，0 禁用），每 200ms 检查停止标记与空闲状态。
   - `abw --session <id> close` 在 agent-browser 成功关闭后停止对应 session 的转发器并删除元数据；`abw close --all` 停止全部转发器。停止通过停止标记触发优雅退出，超时用 TERM/KILL 兜底。
   - `close` 命令跳过转发器创建与 `--cdp` 展开，避免清理前又建立新连接。
6. **Chrome 授权说明**：同一 session 访问同一目标只会在首次建立浏览器级 CDP 连接时触发一次确认；新 session、`close` 后重开、转发器或 agent-browser daemon 重建时再次确认属于 Chrome 连接级安全边界。文档、`abw --help` 与提示文本明确说明，绝不自动点击或修改 Chrome 安全设置。
7. **测试与文档**：新增转发器单元测试（路径、权限、PID 启动标识、空闲解析、目标匹配）与 CLI 端到端测试（同 session 连续命令端口/转发器 PID 不变、不同 session 隔离、`close`/`close --all` 清理端口与元数据、空闲回收、同 session 并发只启动一个转发器）；同步更新 `docs/DESIGN.md`、`docs/PRD.md`、`README.md` 与内嵌 skill。`abw --remote` 的既有复用路径保持不变。

## 备选方案与放弃原因

- **每条命令仍用临时转发器但尝试固定端口**：需跨命令保留端口且并发/崩溃时易冲突，连接仍随父进程结束而断开，无法保证同 session 复用；放弃。
- **每个 session 只常驻一个端口池或全局单转发器**：全局转发器会破坏 session 隔离与不同目标并发访问；端口池仍需生命周期管理且不解决端点重建，增加复杂度；放弃。
- **让 agent-browser 直接经隧道连远端而不经本地转发**：需要修改 agent-browser 的传输与代理能力，且 Chrome 端仍需稳定连接；超出 abw 包装层范围；放弃。
- **自动处理 Chrome 授权弹窗**：属于浏览器安全边界，需要额外权限且不应绕过；明确拒绝。

## 后果

- 正面：`abw --node` 在同一 session 下与 `abw --remote` 一样保持稳定本地端点和 CDP 连接，Chrome 只在首次连接时弹一次确认；`close`/空闲/版本升级会清理或替换旧转发器，避免残留与端口漂移；凭据仍在每条连接时从配置读取并受现有节点鉴权约束。
- 负面 / 限制：常驻转发器是本机后台子进程，需要元数据/锁与崩溃清理逻辑；`close` 之后或 agent-browser daemon 重启后的首次连接仍会触发 Chrome 授权；`ListChrome` 探测依赖 hub（最多 2s），探测失败时保守复用可能延迟感知目标变化；默认空闲 TTL 为 1 小时（可调），长期不关闭会保留一个 loopback 监听进程。
