# 0006：M5 `abx remote` 隧道、`abx skill` 接入口、`abx doctor` 与 `abx status`

- 状态：已接受
- 日期：2026-12-19

## 背景

M5 需要把 Mac 端反向隧道、skill 安装/卸载、环境诊断与状态摘要补齐，并保证隧道启动、进程探测、systemd/launchctl 检查在无真实系统服务与无网络的测试环境可验证。

## 决策

1. **remote 隧道**：`abx remote up` 先确认 pid 存活（重复执行返回已有 pid），再以 1.5s 超时 TCP 探测本机 `127.0.0.1:<port>`；不可连直接报错并提示 `chrome://inspect/#remote-debugging`，不启动 ssh。看护进程用 `setsid sh -c 'while true; do ssh ...; sleep 3; done'` 启动，ssh 选项固定 `BatchMode=yes`、`ExitOnForwardFailure=yes`、`ServerAliveInterval=15`、`ServerAliveCountMax=3`、`-N -R 127.0.0.1:<port>:127.0.0.1:<port>`。pid 以 JSON `{pid,host}` 写 `~/.cache/abx/remote-<port>.pid`（0600），日志追加到同名 `.log`（0600）。`down` 向进程组发 SIGTERM（超时后 SIGKILL）并删 pid 文件。探针、启动器、进程控制均为 trait/闭包注入，便于 mock 单测。
2. **remote setup/uninstall**：`setup` 通过 `ssh -o BatchMode=yes` 先检查远端 `node --version && npm --version`，要求 Node.js 主版本 >= 22 与 npm，不满足即报错且不继续；随后执行 `npm install -g abx-cli && abx init --as sink`。`--dry-run` 只打印两条 ssh 命令。`uninstall` 通过 ssh 执行远端 `abx uninstall`。
3. **skill CLI**：直接复用 `abx::skill` 模块，`--dry-run` 打印目标路径、行数/字节数及扩展章节摘要，不写文件；`--force` 覆盖前备份，卸载时优先恢复最新备份。
4. **doctor/status 分离**：`doctor` 逐项检查（配置、agent-browser、agentcookie、sidecar、state、注册表、systemd/LaunchAgent、端口、remote、skill），单项失败不 panic，JSON 输出统一 envelope `{ok,data:{checks}}`，存在 `fail` 时退出码 1；配置损坏通过 `config::load_lenient` 退回默认并记录 `config` fail。`status` 只读汇总 state/sidecar/注册表/最近注入/remote/skill，始终退出 0（除非主目录不可确定）。
5. **watch 状态文件**：watcher 在非 dry-run 且实际发生注入时写 `~/.cache/abx/watch-state.json`（`lastInjectAt`、`sessions`、`cookies`），供 `abx status` 展示最后注入时间；写入失败忽略，不影响 watch 主循环。
6. **`System::modified` 默认实现**：trait 增加带默认实现的 mtime 查询，真实系统直接读元数据，已有 FakeSys 无需修改即可编译。

## 后果

- 真实 ssh 隧道与远端安装未在本机端到端验证，需在 Mac + n37 环境实测；所有参数构造、状态机与错误路径已有单测/mock 覆盖。
- 所有子命令均已接通，不再有“尚未实现”的占位分支。