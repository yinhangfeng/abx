# 0014：分离 abx 自身 skill 与 abw 改版 agent-browser skill

- 状态：已接受
- 日期：2026-12-21
- 后续变更：`abw` 的 `--node` 入口已改为 `--cdp node://...`，`--remote` 已移除；详见 [ADR 0026](0026-abw-cdp-node-scheme.md)。
- 相关：`docs/adr/0005-m4-init-agentcookie.md`、`crates/abx/src/skill.rs`、`crates/abx/skills/abx/SKILL.md`、`crates/abx/src/bin/abw.rs`、`crates/abx-core/src/wrapper.rs`

## 背景

这里需要两份职责不同的 skill，容易混淆：

1. **abx 自身 skill**：告诉 agent 如何安装/初始化 abx、接入 hub/node、同步 cookie、使用远端 Chrome 与诊断 abx。
2. **abw 改版 agent-browser skill**（最初设计）：给 `abw` 用的浏览器 skill，基于官方 `agent-browser` skill 把命令替换成 `abw` 并追加 abx 扩展，覆盖安装到 `~/.agents/skills/agent-browser/SKILL.md`，让浏览器任务自动走 `abw` 并带上 cookie 同步。

此前实现把两者混在 `abx skill show/install` 中：要么 `show` 输出改版 agent-browser skill，要么把 abx 自身 skill 当作独立全局 skill 由 `abx init` 安装到 `~/.agents/skills/abx/`。两者都不符合预期。

## 决策

1. **abx 自身 skill**
   - 文档位于 `crates/abx/skills/abx/SKILL.md`，通过 `include_str!` 随 CLI 编译进二进制；遵循 writing-for-agents（模型触发 description、带完成标准的接通机器/使用/诊断/边界、环境指针渐进披露、托管标记）。
   - `abx skill show [--json]` 只读输出这份 skill（`--json` 含 `name: "abx"`、`source: "embedded"`、`content`），不落盘、不安装。
   - `abx` 不提供 `skill install/uninstall`，也不会创建 `~/.agents/skills/abx/SKILL.md`。
2. **abw 改版 agent-browser skill**（最初设计）
   - `abx::skill::preview_abw_skill` 读取已安装 agent-browser 包的官方 `skills/agent-browser/SKILL.md`（从可执行文件路径与其 canonicalize 路径向上查找，兼容 nvm 符号链接；找不到时用内置 `BUILTIN_STUB`）。
   - `transform_skill` 一次性把 `agent-browser` 替换为 `abw`，改写 frontmatter `name: agent-browser`，追加中文「## abx 扩展」章节（默认同步与关闭、session 规范、不同步场景、`abx watch`/`inject`、节点网络 `abw --node` / 本机 `abw --remote`、`abx doctor`/`status` 排错、仅 cookie/DBSC 局限）与 `<!-- managed by abx -->` 托管标记。
   - 安装入口放在 `abw`：`abw skill install [--force] [--dry-run]` 写入默认 `~/.agents/skills/agent-browser/SKILL.md`（已有且未 `--force` 报错；覆盖前备份 `SKILL.md.bak.<timestamp>`）；`abw skill uninstall [--dry-run]` 恢复最新备份或删除。`abw skill ...` 在 wrapper 入口拦截，不刷新 state 也不注入 `--state`。
   - `abx init` 保留最初设计：安装 `abw` 后自动执行同一改版 skill 安装（强制覆盖并备份旧文件）；`abx uninstall` 恢复备份或删除。
   - `doctor` / `status` 继续检查默认 `~/.agents/skills/agent-browser/SKILL.md` 是否包含托管标记。
3. `abw skills get core` / `abw skills list` / `abw session id ...` 保持纯信息命令透传（不刷新 state、不注入 `--state`、不写注册表）。

## 后果

- 正面：`abx skill show` 输出真正属于 abx 的操作说明且不污染全局 skill 目录；改版 agent-browser skill 仍由最初设计的替换 + 扩展生成，安装生命周期归属 `abw skill` 和 `abx init/uninstall`，职责清晰；官方 agent-browser 更新 stub 后，改版底稿也能随之更新。
- 负面 / 限制：`abx skill` 只有 `show`；手动重装/卸载改版浏览器 skill 需要使用 `abw skill`；abx 自身 skill 需要与 CLI 功能手动同步维护。
