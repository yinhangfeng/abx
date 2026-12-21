# 0014：内置 abx 自身的 skill 并通过 `abx skill show/install` 提供

- 状态：已接受
- 日期：2026-12-21
- 相关：`docs/adr/0006-m5-remote-skill-doctor-status.md`、`crates/abx/src/skill.rs`、`crates/abx/skills/abx/SKILL.md`、`crates/abx-core/src/wrapper.rs`

## 背景

初版 `abx skill` 读取已安装 agent-browser 包的 `skills/agent-browser/SKILL.md`，把 `agent-browser` 替换为 `abw` 后追加「abx 扩展」章节，并覆盖安装为 `~/.agents/skills/agent-browser/SKILL.md`。存在三个问题：

1. 官方 stub 查找依赖可执行文件路径向上 5 层，nvm 等符号链接布局下读不到包内 stub，实际退回过期内置副本。
2. agent-browser 新版本已把官方 stub 改成短 discovery stub，真正的使用说明由 `agent-browser skills get core` 动态提供；字符串替换无法改写运行时返回内容，追加的扩展章节只是场景罗列，不是一份完整、可触发、有完成标准的 skill。
3. 改写并覆盖官方 agent-browser skill，会把「abx 节点网络怎么安装接入」和「浏览器动作怎么操作」混成一份文档，导致 `abx skill show` 输出的不是 abx 自身的 skill。

## 决策

1. abx 维护自身的 skill 文档 `crates/abx/skills/abx/SKILL.md`（frontmatter `name: abx`），用 `include_str!` 随 CLI 版本编译进二进制；不改写、不覆盖 agent-browser 官方 skill。
2. 文档遵循 writing-for-agents，只覆盖 abx 自身职责：
   - frontmatter 提供模型可调用的 description（安装 abx、hub/node 接入与审批、cookie 同步、远程 Chrome、诊断；含中文触发词），`allowed-tools` 授权 `Bash(abx:*)`、`Bash(abw:*)`、`Bash(npm:*)`、`Bash(ssh:*)`。
   - 正文是带完成标准的「接通机器（安装 → hub → node → 审批 → 验证）」与「使用已接通链路（登录态复用、远端 Chrome）」工作流，加按需诊断与边界；长命令参考通过 `abx --help`、`abx <command> --help`、`abw skills get core` 等环境指针渐进披露。浏览器动作本身的命令参考仍归 agent-browser 官方 skill。
   - 末尾保留 `<!-- managed by abx -->` 托管标记，供 `doctor` / `status` 判断安装状态。
3. `abx skill show` 只读输出内置正文；`install` 写入固定路径 `~/.agents/skills/abx/SKILL.md`（`--force` 覆盖前备份），`uninstall` 恢复备份或删除；不再提供 `--name` 自定义目录名。`show --json` 的 `source` 固定为 `"embedded"`。
4. `abw` 的纯信息命令判定覆盖 `skills ...` 与 `session id ...`：直接透传，不刷新 state、不注入 `--state`、不写 session 注册表。

## 后果

- 正面：`abx skill show` 输出与 CLI 版本一致的 abx 自身 skill；安装 `abx` skill 不会覆盖官方 agent-browser skill；两套 skill 职责清晰，可同时存在并各自演进；`abw skills get core` / `session id` 可按指引安全调用。
- 负面 / 限制：abx 需要自己维护 skill 正文并与功能同步更新；`abx init` 默认安装的是 `abx` skill，不再自动把官方 `agent-browser` skill 改造成 `abw` 版本。