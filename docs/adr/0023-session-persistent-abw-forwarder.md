# 0023：`abw --node` 使用 session 级常驻本地转发器

- 状态：已接受
- 日期：2026-12-23
- 后续变更：转发器机制继续有效，但入口已由 [ADR 0026](0026-abw-cdp-node-scheme.md) 从 `abw --node` 改为 `abw --cdp node://...`，且不再自动追加 `--pin-tab`。
- 相关：`crates/abx/src/forwarder.rs`、`crates/abx/src/lock.rs`、`crates/abx/src/tunnel/client.rs`、`crates/abx/src/bin/abw.rs`、`crates/abx-core/src/wrapper.rs`、`docs/PRD.md`、`docs/DESIGN.md`、`README.md`

## 背景

1. Chrome 144+ 对每条新的浏览器级 CDP WebSocket 连接都会在目标机器弹出一次远程调试授权确认，而不是按 `abw --session` 名称确认。
2. v0.2.0-alpha.16 的 `abw --node` 每条命令都启动一个绑定 `127.0.0.1:0` 的短命后台转发线程，命令结束进程退出后转发器消失；下一条同 session 命令拿到新的随机本地端口，agent-browser daemon 视为新 CDP 端点并重连 Chrome，于是重复弹窗/重新 `relaunched browser`。
3. `abw --remote` 在同一 session 下能复用本机 Chrome 的固定端口与 agent-browser daemon，体验应保持一致；同时不能绕过 Chrome 的用户授权边界，也不能改变节点网络的 allowlist / 一次性 grant / 凭据模型。

## 决策

1. **session 级常驻转发器**：每个有效 agent-browser session（显式 `--session` / `AGENT_BROWSER_SESSION` / 自动 `--session-scope`，缺省回退 `default`）对应一个 detached 常驻转发器子进程（隐藏子命令 `abw __forwarder <spec-file>`）。转发器只绑定 `127.0.0.1:0`，端口在该 session 生命周期内保持不变；同 session 后续命令复用同一个 loopback 端口与 `--cdp ws://127.0.0.1:<port><path>`（或端口回退）端点，agent-browser daemon 不再重连。
2. **元数据与锁**：启动规格、元数据、停止标记与子进程日志放在 `<cache_dir>/forwarders/`（目录 `0700`、文件 `0600`，元数据/标记原子写入），元数据以 `sha256(session)` 命名，记录 `pid`、`process_start`、`port`、稳定 `hub_uid`、`node_uid`、`node_selector`、`target_node`、`target_port`、`chrome_ws_path`、`abw_version`、创建/最近使用时间；不保存 token、`node_key` 等凭据。`ensure_forwarder` / close 在 per-session OS 文件锁（`File::try_lock`，等待上限 10s，保留锁文件，进程崩溃自动释放）下执行，避免同 session 并发命令创建多个转发器；用 PID + 进程启动标识（Linux `/proc/<pid>/stat` starttime、其他 Unix 平台 `ps -lstart`，并排除僵尸进程）防止 PID 复用误判；停止前再次复核启动标识并按进程组发 TERM/KILL，失败保留元数据并报错；版本变化或隧道目标变化时停止旧转发器再新建。
3. **目标匹配与复用**：命令先用当前 uplink 的 `ListChrome`（2s 超时）探测目标节点；命中 online/allowed/chromeListening 且端口一致时，要求稳定 `node_uid` 一致（旧节点无 uid 时比较 selector）；探测失败/节点暂时不可达时，保守复用同 hub、端口、`node_selector`/`node_uid` 匹配的存活转发器，避免 hub 抖动打断 session。`chrome_ws_path` / `node_uid` 迟到解析或 ws 路径变化只在原地更新元数据，不重建转发器、不更换本地端口；只有 hub、目标节点或目标端口等隧道目标变化才重建。每条命令通过本地健康探活标记确认转发器可服务（命中标记直接关闭，不建立远端隧道或消耗 grant）。
4. **鉴权不绕过**：转发器每条新本地连接在独立转发任务内通过 `spawn_blocking` 重新调用 `config::load_for_node_client()`，按稳定 hub uid 找到当前 uplink，读取最新 token / `node_key` / 地址与目标参数，再走现有 `open_tunnel_with_identity` 与目标节点端口白名单、`chrome_access`、一次性 grant 校验；常驻子进程不持有凭据缓存。仅监听 `127.0.0.1`，沿用 256 并发连接上限；Linux 上通过 `/proc/net/tcp` 校验本地对端 UID 与当前进程一致（无法校验收紧为拒绝），macOS 依赖本机单用户隔离。
5. **生命周期与清理**：
   - 空闲回收按“活跃本地连接数为 0 持续 TTL”计算（默认 3600s，`ABX_FORWARD_IDLE_SECS` 可覆盖，0 禁用并记录告警），每 200ms 检查绑定自身 PID 的停止标记、元数据归属与空闲状态；元数据被删除/替换时转发器自清理退出。
   - `abw --session <id> close` 无论 agent-browser 退出码如何都尽力停止对应 session 的转发器并删除元数据；`abw close --all` 停止全部转发器。停止通过停止标记触发优雅退出，超时用 TERM/KILL 兜底。
   - `close` 是纯控制命令：跳过转发器创建、`--cdp` 展开、state 注入、Cookie 刷新与 session 注册表写入；同 session 切到本机/`--remote`/`--cdp` 目标时回收旧 node 转发器。
6. **Chrome 授权说明**：同一 session 访问同一目标只会在首次建立浏览器级 CDP 连接时触发一次确认；新 session、`close` 后重开、转发器或 agent-browser daemon 重建时再次确认属于 Chrome 连接级安全边界。文档、`abw --help` 与提示文本明确说明，绝不自动点击或修改 Chrome 安全设置。
7. **测试与文档**：新增转发器单元测试（路径、权限、PID 启动标识、空闲解析、兼容复用与迟到字段更新、停止标记 PID 绑定、OS 文件锁）与 CLI 端到端测试（同 session 连续命令端口/转发器 PID 不变、不同 session 隔离、`close`/`close --all` 成功与失败都清理端口与元数据、本机目标切换回收、元数据删除自退出、空闲回收、同 session 并发只启动一个转发器）；同步更新 `docs/DESIGN.md`、`docs/PRD.md`、`README.md` 与内嵌 skill。`abw --remote` 的既有复用路径保持不变。Windows 暂不在发布平台内（依赖 Unix `ps`/进程组与控制台 detach 语义）。

## 备选方案与放弃原因

- **每条命令仍用临时转发器但尝试固定端口**：需跨命令保留端口且并发/崩溃时易冲突，连接仍随父进程结束而断开，无法保证同 session 复用；放弃。
- **每个 session 只常驻一个端口池或全局单转发器**：全局转发器会破坏 session 隔离与不同目标并发访问；端口池仍需生命周期管理且不解决端点重建，增加复杂度；放弃。
- **让 agent-browser 直接经隧道连远端而不经本地转发**：需要修改 agent-browser 的传输与代理能力，且 Chrome 端仍需稳定连接；超出 abw 包装层范围；放弃。
- **自动处理 Chrome 授权弹窗**：属于浏览器安全边界，需要额外权限且不应绕过；明确拒绝。

## 后果

- 正面：`abw --node` 在同一 session 下与 `abw --remote` 一样保持稳定本地端点和 CDP 连接，Chrome 只在首次连接时弹一次确认；`close`/空闲/版本升级会清理或替换旧转发器，避免残留与端口漂移；凭据仍在每条连接时从配置读取并受现有节点鉴权约束。
- 负面 / 限制：常驻转发器是本机后台子进程，需要元数据/锁与崩溃清理逻辑；`close` 之后或 agent-browser daemon 重启后的首次连接仍会触发 Chrome 授权；`ListChrome` 探测依赖 hub（最多 2s），探测失败时保守复用可能延迟感知目标变化；默认空闲 TTL 为 1 小时（可调），长期不关闭会保留一个 loopback 监听进程；loopback 对端 UID 校验只在 Linux 生效（macOS 依赖单用户本机隔离）；Windows 暂不在发布平台内。`abw close` 清理失败时不会删除元数据，便于后续重试定位。
