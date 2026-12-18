# 0005：M4 `abx init` / `abx uninstall`、`abx agentcookie` 包装与 agentcookie 托管下载

- 状态：已接受
- 日期：2026-12-19

## 背景

M4 需要在本机（macOS source）或远端 Linux（sink）上一键准备 agentcookie 与 abx 常驻服务，并保证重复执行幂等、卸载可控、测试不依赖真实网络与系统服务。

## 决策

1. **系统交互抽象**：`abx::system::System` trait 封装文件读写/删除/复制、目录枚举、命令执行、uid 与平台判断；`RealSystem` 为生产实现（原子写、0600/0700 权限），测试用 `FakeSys` 完整记录文件与命令。
2. **纯模板生成**：`abx::templates` 输出 `config.toml`、`sink.yaml`、`source.yaml`、LaunchAgent plist 与 systemd user 单元文本。abx 生成的文件都带 `# managed by abx`（plist 用 `<!-- managed by abx -->`）；`abx uninstall` 只删除带标记的文件，用户自有文件保留并提示。`sink.yaml` 已有内容时仅追加缺失的 `live_cdp` / `skip_chrome_sqlite` / `listen` 字段且写入前备份；`source.yaml` 已有则不覆盖，缺 `--sink-url` 时跳过并警告。
3. **托管 agentcookie 二进制**：固定版本（默认 `v1.11.0`）存放于 `<data_dir>/bin/agentcookie-<version>`。下载用系统 `curl`（不引入 HTTPS 客户端依赖），按 `checksums.txt` 校验 sha256，macOS 额外 `codesign --verify --deep --strict`；目标已存在时幂等跳过。支持 `ABX_AGENTCOOKIE`、`ABX_AGENTCOOKIE_MIRROR`、`ABX_AGENTCOOKIE_ASSET` 适配 GitHub 不可达或已有本地二进制。下载器以 `Downloader` trait 注入 mock 测试。
4. **`abx agentcookie` 透传**：禁用 clap 子命令自带的 `--help/--version`，全部参数原样转发；退出码透传（信号按 `128 + signal`），找不到二进制退出 127 并提示 `abx init` / `ABX_AGENTCOOKIE`。
5. **常驻服务降级**：`abx init` 生成 systemd user 单元并尝试 `daemon-reload` + `enable --now`（source 侧 `launchctl bootout/bootstrap`），命令不可用或失败不阻断，降级为警告并打印可手工执行的命令。`--dry-run` 不写任何文件也不执行命令，仅输出 `[dry-run]` 动作清单。
6. **skill 管理**：改版 skill 默认安装到 `~/.agents/skills/agent-browser/SKILL.md`，`--force` 覆盖前备份为 `SKILL.md.bak.<ts>`；卸载时若有最新备份则恢复，否则删除。

## 后果

- 本机可完整单测所有模板、状态机与失败路径；真实 GitHub 下载与 n37/Mac 端到端需在有网环境验证。
- 托管二进制随数据目录保留在卸载之后，用户可随时手动清理。
