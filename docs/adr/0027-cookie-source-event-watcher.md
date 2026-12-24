# ADR 0027：cookie source 改为事件驱动的 fs watcher（对齐 agentcookie）

- 状态：已接受
- 日期：2026-12-24

## 背景

source 节点原来每 3 秒轮询 Chrome `Cookies` 数据库的 mtime。这个频率对一台长期在线的笔记本偏高：多数轮询没有变化，却要反复 stat 数据库、读配置并进入推送判定；而 Chrome 在写入 Cookie 时经常连续 rename / 写 WAL，固定轮询既容易漏掉两次采样之间的短暂变化，也无法把连续写入合并成一次导出。

用户明确要求与 agentcookie 的 watcher 行为一致，并保留 source 端持续扫描/推送作为离线可用性的主路径：source 通常是笔记本，可能长时间离线，sink 只能依赖最后一次成功推送，因此不能因为“当前没有订阅者”就停止扫描或推送。

## 决策

### 1. 用 `notify` 监听 Cookies 父目录

- 监听目录而不是文件本身：Chrome 使用 rename-on-write，直接 watch 文件会在第一次替换后失效。
- 只处理文件名 `Cookies`、`Cookies-wal`、`Cookies-journal`、`Cookies-shm` 的事件；文件名比较大小写不敏感。
- 只上报父目录路径的目录级事件也会触发一次检查，由 debounce 后的 DB 签名兜底。
- 事件到达后做 500ms debounce，合并 Chrome 的连续写入。
- 监听器创建或 watch 失败时，降级为 3 秒 fallback poll；baseline 仍保留。
- 运行中的 watcher 每 5 分钟重建一次；baseline 发现 DB 已变化但 fs 通道没有事件时也会主动重建，避免 FSEvents/inotify 静默失效。

### 2. 推送节流与 baseline

| 项 | 取值 |
| --- | --- |
| debounce | 500ms |
| 最小推送间隔 | 30s |
| baseline | 30s |
| 启动 | 立即 export + push 一次 |
| 推送中事件 | 当前推送结束后由 baseline 合并处理，不排队 |
| 失败退避 | 每 target 30s → 60s → 2m → … → 30m |

默认值可用 `ABX_COOKIE_DEBOUNCE_MS` / `ABX_COOKIE_MIN_PUSH_SECS` / `ABX_COOKIE_BASELINE_SECS` / `ABX_COOKIE_FALLBACK_SECS` 调低（调试/测试用，生产不建议缩短）。

baseline 每 30 秒重读配置、检查 DB 签名（`Cookies` + `-wal` + `-journal` + `-shm` 的 mtime + size + 首尾各 4 KiB 采样哈希）、补发失败 target 并处理退避到期。baseline 与 fallback 都是自动路径，统一受最小推送间隔约束；只有显式 pull 可以绕过节流。它不做无条件全量推送：abx sink 不重启 Chrome，不需要像 agentcookie 那样靠每 30 秒全量 push 重建 pull cache。

### 3. 导出前后各取一次 DB 签名

export 期间数据库再变化时设置 `retry_export`，下一轮重新导出，避免长期落后于 Chrome 的真实状态。签名加入首尾采样哈希，用于兜住「同尺寸、同 mtime」的内容改写；完整 hash 一个几十 MB 的 Cookies 库成本过高，采样是成本与漏检率之间的折中。

### 4. 不因“没有订阅者”停止

是否推送仍只由 `[[node.peers]]` 的 `enabled && send_cookie` 决定；没有可用 peer 时 worker 不导出，但有 peer 就持续监听并推送。source 离线期间 sink 拿到的是最后一次成功快照，这是 push 主路径的预期语义。

## 后果

- 正常静默时 source 每 30 秒才做一次轻量 stat，Chrome 写入后最多 500ms debounce + 30 秒节流窗口内推送。
- 实时性上限从“3 秒轮询”变为“30 秒最小推送间隔”；需要立即刷新时由 sink 侧 pull（ADR 0028）绕过节流。
- 新增依赖 `notify 8`；当前工具链 Rust 1.89，`notify 9` 需要 1.91，暂不升级。
- 旧 `cookie_sync::run_source_worker` 已删除；`source_worker_tick` 仅保留为测试用的历史轮询回归路径，生产入口只有 `cookie_watch`。
