# 0014：内置 abx 提供的 skill 内容并通过 `abx skill show/install` 提供

- 状态：已接受
- 日期：2026-12-21
- 相关：`docs/adr/0006-m5-remote-skill-doctor-status.md`、`crates/abx/src/skill.rs`、`crates/abx/skills/agent-browser/SKILL.md`、`crates/abx-core/src/wrapper.rs`

## 背景

初版 `abx skill` 读取已安装 agent-browser 包的 `skills/agent-browser/SKILL.md`，把 `agent-browser` 替换为 `abw` 后追加「abx 扩展」章节。存在三个问题：

1. 官方 stub 查找依赖可执行文件路径向上 5 层，nvm 等符号链接布局下读不到包内 stub，实际退回过期内置副本。
2. agent-browser 新版本已把官方 stub 改成短 discovery stub，真正的使用说明由 `agent-browser skills get core` 动态提供；字符串替换无法改写运行时返回内容，追加的扩展章节只是场景罗列，不是一份完整、可触发、有完成标准的 skill。
3. `abw skills get core` 与 `abw session id --scope worktree` 未被识别为纯信息命令，会被默认 managed 路径刷新 state 并注入 `--state`。

## 决策

1. abx 维护一份真正的 skill 文档：`crates/abx/skills/agent-browser/SKILL.md`，用 `include_str!` 随 CLI 版本编译进二进制；不再读取/改写第三方 agent-browser stub。
2. 文档遵循 writing-for-agents：
   - frontmatter 提供模型可调用 description（浏览器动作、登录态/cookie 同步、远程 Chrome、abx 安装与 hub/node 接入及诊断的触发分支），`allowed-tools` 授权 `Bash(abx:*)`、`Bash(abw:*)`、`Bash(npm:*)`、`Bash(ssh:*)`。
   - 正文是带完成标准的接通机器工作流（安装 → hub → node → 审批 → 验证）、使用链路（登录态复用、远端 Chrome）、按需诊断与边界；长命令参考通过 `abw skills get core` / `abw skills list` / `abx --help` / `abx doctor` / `abx status` 等环境指针渐进披露，不复制易过期内容。
   - 末尾保留 `<!-- managed by abx -->` 托管标记，供 `doctor` / `status` 判断安装状态。
3. `abx skill show` 与 `install` 共用 `render_skill`（仅按目录名改写 frontmatter `name`）；`show --json` 的 `source` 固定为 `"embedded"`；默认安装名仍为 `agent-browser`，覆盖官方 skill 以让浏览器任务走 `abw`。
4. `abw` 的纯信息命令判定覆盖 `skills ...` 与 `session id ...`：直接透传，不刷新 state、不注入 `--state`、不写 session 注册表。

## 后果

- 正面：`abx skill show` 始终输出与 CLI 版本一致、结构完整、可直接被 agent 触发的 skill；不依赖 agent-browser 包目录结构；`abw skills get core` / `session id` 可按 skill 指引安全调用。
- 负面 / 限制：abx 需要自己维护 skill 正文并与功能同步更新；agent-browser 的浏览器详细命令参考仍通过其 CLI 提供，skill 明确要求在 abx 环境中把 `agent-browser` 替换为 `abw`。
