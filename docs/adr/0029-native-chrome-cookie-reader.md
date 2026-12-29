# 0029：内置 macOS Chrome Cookie 读取与钥匙串授权

- 状态：已接受（Linux 支持由 ADR 0030 扩展）
- 日期：2026-12-29
- 相关：`docs/adr/0030-linux-chrome-cookie-source.md`、`docs/adr/0005-m4-init-agentcookie.md`、`docs/adr/0016-native-cookie-sync.md`、`docs/adr/0020-keychain-auth-pause-and-setup.md`、`crates/abx/src/chrome_cookie/`、`crates/abx/src/{cookie_sync.rs,cookie_watch.rs,init.rs,doctor.rs,bin/abx.rs}`

## 背景

1. 加入节点网络原生加密同步后，abx 对旧 `agentcookie` 的依赖只剩两项：source worker 调 `agentcookie --config-dir <home>/.config/agentcookie export` 读取并导出本机 Chrome Cookie；`abx agentcookie setup` 调 `agentcookie wizard set-keychain-access` 完成一次性 macOS 钥匙串授权。
2. 维护这个外部二进制需要保留整套下载/校验/托管/透传逻辑（`agentcookie.rs`、`ABX_AGENTCOOKIE*` 环境变量、`blocklist.yaml` 模板、GitHub Release 资产校验等），而这两项能力本身代码量有限、边界清晰，继续依赖会带来额外的供应链、版本与排障成本。
3. 旧透传命令的退出码/参数行为与 `abx cookie` 子命令不一致，钥匙串未授权识别还依赖匹配 `agentcookie` 的 stderr 文本，容易随上游输出变化而失效。

## 决策

1. **在 abx 内实现最小读取链路**：新增 `crates/abx/src/chrome_cookie/`：
   - `db.rs`：只读 SQLite 打开本机默认 profile 的 `~/Library/Application Support/Google/Chrome/Default/Cookies`（URI 加 `mode=ro&immutable=1`）。
   - `crypto.rs`：Chrome v10 解密（PBKDF2-HMAC-SHA1 `saltysalt` 1003 次派生 16 字节密钥 + AES-128-CBC，IV 16 空格、PKCS#7；兼容 Chrome 127+ `SHA-256(host_key)` 32 字节前缀校验剥离；非 UTF-8 lossy；空密文回退明文 value；未来 `v20` 等显式报错）。
   - `dbsc.rs`：只保留与旧 agentcookie 默认导出等价的 Google/YouTube 账号 session cookie 过滤。
   - `keychain.rs`：通过 `/usr/bin/security`（而非 Security.framework）读取 `Chrome Safe Storage` 密码与设置 `apple-tool:,apple:` partition；带超时/子进程清理、typed error（超时、未授权、钥匙串锁定、条目缺失、命令失败、非 macOS），错误摘要会对登录密码与 Safe Storage 密码脱敏；授权先解锁 login keychain，合并重复 Safe Storage 条目时先读取原值，读取失败绝不删除，删除/重建失败会明确报告是否可能丢失条目。
   - `mod.rs`：`ChromeCookieReader` 通过 `SafeStorage` trait 解耦钥匙串，输出既有 `ExportedCookie` 结构；先读 DB 再取钥匙串密码，Google session cookie 在解密前过滤；单条 Cookie 解密失败跳过并记录告警（不含 Cookie 值），不阻断其余条目。
2. **新授权命令**：新增 `abx cookie setup-keychain`：交互终端提示输入一次登录密码（`rpassword`，不落日志）→ 通过 `/usr/bin/security` 解锁 login keychain 并设置 partition（合并重复项并验证）→ 用内置读取器验证一次导出 → 成功写回 `cookie-source-state.json` 为 `ok` 并解除后台暂停；授权失败写回 `needs_authorization`（非授权类错误写 `error`）并返回非零，验证失败保留导出逻辑记录的状态并返回非零。首次在 macOS source 上开启 `send_cookie` 时仍按 ADR 0020 自动触发同一流程，非交互终端拒绝修改并提示手工运行新命令。
3. **兼容与移除**：
   - 保留隐藏兼容别名 `abx agentcookie setup` 与 `abx agentcookie wizard set-keychain-access`（打印弃用提示并委托新流程）及对应 `--help`，其它 `abx agentcookie ...` 参数直接退出 2。
   - 删除 `agentcookie.rs`、init 中的下载/校验/blocklist 生成、`ABX_AGENTCOOKIE`/`ABX_AGENTCOOKIE_MIRROR`/`ABX_AGENTCOOKIE_ASSET` 环境变量与透传包装；旧环境变量若仍设置，启动时打印弃用告警并忽略。
   - 线上 `ExportedCookie` 格式、sidecar 路径 `~/.agentcookie/sources/...`、`cookie-source-state.json` 保持不变；旧托管二进制与旧 `~/.config/agentcookie/` 文件不主动删除，`abx uninstall` 仍按 managed 标记清理旧配置。
4. **错误识别与诊断**：钥匙串未授权改为遍历 anyhow 错误链 downcast `KeychainError` 的 typed 判断（`Timeout`/`NoGrant`/`Locked`），不再匹配 stderr 字符串；非 GUI 会话下 `security find-generic-password` 可能只返回退出码 36 且 stderr 为空，也归入 `Locked`。`abx doctor` 对 source 节点用 `chrome-cookies` 检查替代原 `agentcookie` 检查：非 macOS 或缺少 `/usr/bin/security` 或 Chrome Cookies 数据库时 warn。source 状态提示统一改为 `abx cookie setup-keychain`。
5. **same_site 兼容修复**：导出端输出 `none`/`lax`/`strict`/`unspecified`；sink 端同时接受旧值 `no_restriction` 映射为 None。

## 备选方案与放弃原因

- **继续托管/下载 agentcookie 二进制**：仅剩两项小能力却需维护资产/校验/透传与外部版本，且 keychain 未授权只能靠 stderr 文案匹配，放弃。
- **使用 Security.framework 而非 `/usr/bin/security`**：写入 `apple-tool:,apple:` partition 需要读取登录密码；命令行在 Apple 签名工具下享有稳定的免交互 partition，且不随 abx 升级改动授权对象，放弃引入 Security.framework。
- **移植 agentcookie 的 blocklist/source-sink 配置、LaunchAgent inner-runner、codesign**：均为旧远程同步/独立服务设计，abx 已有节点网络、sidecar 与 systemd/LaunchAgent，不需要，放弃。
- **支持任意 Chrome profile/非默认路径或未来 v20 解密**：超出当前需求；默认 profile 先满足 source 主流程，遇到未知密文格式显式报错，留待后续按需扩展。

## 后果

- 正面：abx 不再依赖外部 `agentcookie` 二进制，source 读取、钥匙串授权与诊断在同一进程内完成；错误分类稳定；安装/卸载更简单；现有同步协议、sidecar 与状态文件完全兼容，老用户无需重新授权即可继续工作（partition 已授予 `apple-tool:,apple:`）。
- 负面 / 限制：Chrome Cookie source 最初仅支持 macOS + 默认 profile（`Default/Cookies`），Linux 支持见 ADR 0030；SQLite 以 `immutable=1` 只读打开，不读取尚未 checkpoint 的 WAL 数据；密码经 `/usr/bin/security` 的 argv 传递（`ps` 可见）且 `String` 未清零；`/usr/bin/security` 在超时/无权限时可能残留错误文案，需依赖 typed 错误判定；后续 Chromium 若更换 Cookie 加密格式需在 `crypto.rs` 内维护兼容。
- 修订：本 ADR 取代 ADR 0005 的托管下载/透传部分，以及 ADR 0020 中的外部读取器与 `agentcookie setup` 实现部分；ADR 0020 的“未授权暂停/自动恢复/首次开启触发”状态机继续有效。
