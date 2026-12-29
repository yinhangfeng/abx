# 0020：macOS 钥匙串未授权时暂停后台 cookie 导出并提供一次性授权

> 注：外部 `agentcookie` 二进制已由 [ADR 0029](0029-native-chrome-cookie-reader.md) 的内置 `chrome_cookie` 读取器取代。本文中调用 `agentcookie export` / `agentcookie wizard set-keychain-access` 的实现细节已过时；状态机、暂停恢复与首次开启触发流程仍有效，授权命令现为 `abx cookie setup-keychain`（`abx agentcookie setup` / `wizard set-keychain-access` 仅保留弃用兼容别名）。

- 状态：已接受（外部读取器实现部分由 0029 取代）
- 日期：2026-12-22
- 相关：`docs/adr/0016-native-cookie-sync.md`、`docs/adr/0029-native-chrome-cookie-reader.md`、`crates/abx/src/{cookie_sync.rs,chrome_cookie/,status.rs,doctor.rs,bin/abx.rs}`

## 背景

1. source 节点由 `abx node` 内置 worker 调 `agentcookie export` 读取本机 Chrome Cookies。macOS 上读取 `Chrome Safe Storage` 受 Keychain 保护；首次或权限失效时 `security` 会弹出系统授权框，等待用户输入登录密码。
2. `agentcookie export` 对 Keychain 读取有 10 秒超时；超时后 worker 仍失败并设置 `retry_export=true`，3 秒后再次调用，导致授权弹窗被反复触发。用户在弹窗里点“始终允许”也可能因请求已超时/旧 `security` 进程残留而无效，关掉后又继续弹。
3. 后台守护进程没有交互终端，不应依赖可能无限期等待的系统弹窗；但完全跳过首次钥匙串授权会绕过 macOS 的安全边界，而直接用 `agentcookie wizard set-keychain-access --any-app` 放宽 ACL 又不安全。

## 决策

1. **持久化 source 状态**：新增 `~/.cache/abx/cookie-source-state.json`（0600，原子写），记录 `{status: ok|needs_authorization|error, updatedAt, lastSuccessAt?, lastError?, hint?}`。`lastError` 经去控制字符并截断，不保存 Cookie 值或密码。
2. **识别钥匙串未授权**：`agentcookie export` 失败时匹配已知 Keychain 错误特征（Chrome Safe Storage 读取超时、尚未加入 Safe Storage partition、Keychain access denied、login keychain locked、User interaction not allowed）。命中则写 `needs_authorization` 并附带可操作提示；其它失败写 `error`；成功导出写 `ok`。
3. **后台暂停与自动恢复**：source worker 在每轮导出前读取状态；状态为 `needs_authorization` 时直接跳过，不调用 `agentcookie export`，避免每 3 秒重试触发系统弹窗。状态恢复为 `ok` 后，下一轮按既有 `retry_export`/Chrome DB mtime 逻辑自动重新导出并推送，无需重启服务或重新授权。
4. **一次性交互授权命令**：新增 `abx agentcookie setup`（同时拦截等价旧形式 `abx agentcookie wizard set-keychain-access`）。它在当前交互终端调用托管 agentcookie 的 `--config-dir <home>/.config/agentcookie wizard set-keychain-access`（继承 stdio，由用户输入一次登录密码；不传 `--any-app`），随后调用 `export_local_cookies_blocking` 验证能成功读取；验证成功后写回 `ok` 并打印成功，失败保留原暂停状态并返回非零退出码。其它 `abx agentcookie <args...>` 仍原样透传。
5. **可观测性**：`abx status [--json]` 增加 `cookieSourceState`（不存在状态文件时为 `null`），人类输出显示 `status`/`updatedAt`/`lastSuccessAt`/`lastError`/`hint`；`abx doctor` 对 source 节点增加 `cookie-source` 检查项，对 `needs_authorization`/`error` 报 warn 并提示运行 `abx agentcookie setup`。
6. **首次开启时前台自动触发**：macOS source 上执行 `abx node peer set/add ... --send-cookie on` 或 `abx node peer on <启用且已设置 send_cookie=true 的 peer>`，若修改后存在 `enabled && send_cookie` 目标且状态缺失/为 `needs_authorization`，CLI 在写配置前于当前交互终端自动执行第 4 条授权流程；成功后才写入/启用，失败或用户取消则保持原配置不变。非交互终端（stdin 非 TTY）不运行向导、不修改配置，返回非零并提示先手工运行 `abx agentcookie setup`。已有 `ok` 或普通 `error` 状态不重复触发。这样用户无需预先记住单独运行 setup 命令，同时后台守护进程仍不弹窗、不等待密码。

## 备选方案与放弃原因

- **后台一直重试或无限期等待弹窗**：用户不会一直守着终端；超时后重试会叠加弹窗/残留进程，体验与安全性都差，放弃。
- **`wizard set-keychain-access --any-app` 或关闭 Keychain 检查**：放宽任意程序读取 Chrome Safe Storage 的安全边界，放弃。
- **把 source 改成 CDP/Chrome 扩展直读**：可绕开 Keychain 且真正零交互，但需要改浏览器启动/调试配置或维护扩展与本机桥接，超本次范围，留作后续独立方案。

## 后果

- 正面：未授权时后台安静暂停，不再循环弹窗；`status`/`doctor` 能明确看到原因与修复命令；用户在交互终端执行一次 `abx agentcookie setup` 后自动恢复同步，无需改 `send_cookie` 或重启服务。
- 负面 / 限制：首次/权限失效时仍需用户交互输入一次登录密码；worker 暂停期间不会自行探测权限变化，必须通过 `abx agentcookie setup`（或其它成功走 abx 导出路径的操作，例如本机 `abw` 新建受管 session 成功导出）写回 `ok` 才会恢复；`abx` 不修改 agentcookie 内部 10 秒超时逻辑。