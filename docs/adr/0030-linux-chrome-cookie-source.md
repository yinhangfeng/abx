# 0030：Linux Chrome Cookie source 支持

- 状态：已接受
- 日期：2026-12-29
- 相关：`docs/adr/0029-native-chrome-cookie-reader.md`、`crates/abx/src/chrome_cookie/`、`crates/abx/src/{cookie_sync.rs,cookie_watch.rs,init.rs,doctor.rs,bin/abx.rs}`

## 背景

1. ADR 0029 内置的 Chrome Cookie 读取器只支持 macOS：数据库路径写死为 `~/Library/Application Support/Google/Chrome/Default/Cookies`，`SafeStorage` 只返回 `String` 且非 macOS 直接返回 `UnsupportedPlatform`。
2. 用户需要 Linux 机器也能作为 cookie source（本机安装 Google Chrome 并登录站点，读取并同步到 sink）；Linux 节点默认仍应保持 `sink`，只在显式 `--cookie-sync source` 时启用 source。
3. Linux Chrome 的 Cookie 加密与 macOS 不同：`v10` 对应 basic password store（固定密码 `peanuts`），`v11` 对应 Secret Service 中的 Safe Storage 密钥；两者 PBKDF2 均为 1 次迭代（macOS 为 1003 次），AES-128-CBC、IV 16 空格、salt `saltysalt` 相同。

## 决策

1. **平台抽象**：`ChromePlatform { MacOs, Linux }`（`current()` 按编译目标选择）。数据库路径按平台解析：macOS `~/Library/Application Support/Google/Chrome/Default/Cookies`，Linux `$XDG_CONFIG_HOME/google-chrome/Default/Cookies`（绝对 `XDG_CONFIG_HOME` 优先，未设置或非绝对路径回落 `~/.config/google-chrome/Default/Cookies`）；只支持 Google Chrome 默认 profile。
2. **Linux 解密**：`PBKDF2-HMAC-SHA1(password, "saltysalt", 1, 16)` 派生 AES-128 密钥，AES-128-CBC（IV 16 空格、PKCS#7），兼容 Chrome 127+ 的 `SHA-256(host_key)` 32 字节前缀校验剥离。`v10` 使用 `peanuts`，`v11` 使用 Secret Service 读取的 Safe Storage secret；macOS 规则（仅 `v10`、1003 次迭代）保持不变。
3. **Linux 密钥读取**：使用纯 Rust `secret-service` crate（target-specific 依赖，启用 `crypto-rust`）的 blocking API，`EncryptionType::Plain`，避免依赖外部 `secret-tool`。通过 `zbus` 连接 `method_timeout(10s)` 并叠加整体 10s 读取超时，超时映射 `KeychainError::Timeout`，避免 D-Bus/keyring 挂死 source worker。按 `application=chrome` 优先、`application=chromium` 兜底搜索，优先精确标签 `Chrome Safe Storage`/`Chromium Safe Storage`；本轮 `chrome` 的 unlocked 条目选择失败（如只有 `Chrome Safe Storage Control`）不会阻止继续尝试 `chromium`，且兜底选择排除含 `control` 的标签，避免误读控制器密钥。只读取 unlocked item，不主动调用可能弹 GUI 的 unlock 流程。locked/prompt 映射为 `KeychainError::Locked`；`Unavailable` 及 D-Bus `ServiceUnknown`/`NameHasNoOwner` 映射为 `KeychainError::SecretServiceUnavailable`（提示安装/启动 GNOME Keyring/libsecret）；其它错误脱敏截断。KDE KWallet 是另一套 D-Bus API，本次不实现。
4. **按前缀懒加载**：macOS 保持导出前读取钥匙串；Linux 仅在遇到 `v11` Cookie 时访问 Secret Service 并缓存密钥，明文与 `v10`/basic Cookie 不访问 keyring，避免无 keyring 环境失败。
5. **CLI / init / doctor**：
   - `abx init` / `refresh_cookie_configuration` 允许 Linux 显式 `--cookie-sync source`，非 macOS/Linux 仍拒绝；Linux 未指定时默认仍为 `sink`。
   - `abx cookie setup-keychain` 在 Linux 上不输入登录密码，直接验证当前 Secret Service/keyring 可读并执行一次导出，成功写 `ok`，失败按既有规则写 `needs_authorization`/`error`；首次开启 `send_cookie` 的强制交互授权仍只用于 macOS。
   - `abx doctor` 的 `chrome-cookies` 检查接受 Linux（不要求 `/usr/bin/security`），缺少 Chrome 数据库仍 warn；Linux 找到数据库时报告支持 Secret Service v11 与 basic/v10，并明确 system keyring 尚未探测、可用 `abx cookie setup-keychain` 验证。
   - `abx init` help、`abx cookie setup-keychain --help`、内置 skill 与 README/PRD/DESIGN 文档同步更新。
6. **依赖门控**：`secret-service`/`zbus` 仅作为 Linux target 依赖并登记在 workspace dependencies；`rpassword` 仅作为 macOS target 依赖（Linux setup 流程不需要密码输入）。`setup_keychain_exit_code` 按 macOS/Linux/其它平台三分，其它平台返回不支持且不引用 macOS 专属符号。

## 备选方案与放弃原因

- **调用 `secret-tool` CLI 读取密钥**：需要用户额外安装 `libsecret-tools`，还要解析命令输出与错误文案；直接使用 `secret-service` crate 更稳定且可做 typed 错误分类，放弃。
- **自行实现 D-Bus 协议**：增加维护成本与 unsafe/异步复杂度，成熟 crate 已提供 blocking API，放弃。
- **同时支持 KDE KWallet**：KWallet 使用不同的 D-Bus API（folder `Chrome Keys` / key `Chrome Safe Storage`），当前 WSL/GNOME Keyring 环境无法验证，先明确不支持并保留扩展点。注意 Chrome 在新版中可能根据桌面环境选择 KWallet 后端，使用 KDE 的用户需要等待后续支持或改用 GNOME/libsecret。
- **支持 Chromium/多 profile 或 `org.freedesktop.portal.Secret`**：超出本次范围，保留默认 profile + Chrome/Chromium Secret Service 兜底。

## 后果

- 正面：Linux 机器可作为 Chrome Cookie source，复用既有 source worker、加密传输与 sink sidecar 格式；无 keyring 时 `v10`/basic 仍可工作；macOS 行为不变。
- 负面 / 限制：Linux 仅支持 Google Chrome 默认 profile；`v11` 依赖已解锁的 Secret Service（GNOME Keyring/libsecret），KDE KWallet 暂不支持；Chrome 若改用新的 key provider（如 portal）需在 `linux_keyring.rs` 扩展；只在后台不主动解锁。Linux 遇到 `needs_authorization` 时不会像 macOS 那样暂停 worker，而是由 baseline/事件周期重试，解锁后自动恢复（`abx cookie setup-keychain` 可立即验证）；secret/key 在内存释放前不做显式 zeroize（与既有 macOS 实现一致）。验证覆盖真实 `v10` 库、`v11` 单元往返及隔离 D-Bus/gnome-keyring 会话下的真实 Secret Service v11 端到端（后者为开发环境手工端到端验证）；仍需在带 GNOME Keyring 的桌面 Chrome 上补充真实条目命名验证。