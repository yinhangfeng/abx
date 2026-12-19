# 0007：M6 文档定稿、已实现契约与 npm 打包验证

- 状态：已接受
- 日期：2026-12-19

## 背景

M0–M5 已交付全部功能，M6 需要把 README、PRD 状态与已实现契约同步，并验证 npm 包结构与发布脚本；真实 Mac + n37 端到端因本机网络与设备限制无法执行，需要形成可复核的清单与限制说明。

## 决策

1. **文档分工**：README 面向使用者（安装、角色、快速开始、命令速查、配置、排错）；`docs/DESIGN.md` 记录模块结构、路径权限、关键契约、与 PRD 草案的差异、真机端到端验证清单与已知限制；PRD 状态改为已实现并补充 §10.1 决策结论；DEV_PLAN 记录 M0–M6 全部实施备注。
2. **agentcookie 版本与下载**：固定 `v1.11.0`、GitHub Release `checksums.txt` + sha256 + macOS codesign；已联网核实官方资产为 `agentcookie_1.11.0_{linux_amd64|linux_arm64|darwin_universal}.tar.gz`，下载后按 checksums.txt 校验压缩包 sha256，再用系统 tar 解压提取 `agentcookie` 二进制并验签；仍保留 `ABX_AGENTCOOKIE_ASSET` / `ABX_AGENTCOOKIE_MIRROR` / `ABX_AGENTCOOKIE` 作为兜底。
3. **远端初始化**：`abx remote setup` 采用远端 `npm install -g abx-cli && abx init --as sink`（先校验 Node.js >= 22 与 npm），不引入额外安装脚本下载路径。
4. **skill uninstall 对齐 PRD**：补齐 `--dry-run`，与 README/PRD 一致。
5. **打包验证**：`npm pack --dry-run`（`npm/abx-cli` 产出 4 个文件）与 `scripts/publish-npm.sh 0.1.0 <fake-dist> --dry-run`（4 个平台子包 + 主包均 dry-run 通过）作为本机可执行的验收；发布脚本未改动。
6. **端到端验证**：真实 Mac source + n37 sink + remote 隧道链路需要真机与网络环境，整理为 `docs/DESIGN.md` §5 的 9 步清单待复核。

## 后果

- 文档与代码契约一致，使用者可按 README 完成安装/初始化/排错。
- 真实 agentcookie 下载资产名、n37 + Mac 端到端仍需在真机环境确认；若 Release 资产命名不符，只需调整 `agentcookie.rs` 的 asset 映射或使用环境变量覆盖。
