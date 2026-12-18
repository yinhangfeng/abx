# abx

Agent Browser eXtension Kit — 把 Mac Chrome 的登录态（通过 [agentcookie](https://github.com/mvanhorn/agentcookie)）同步给远端机器上的 [agent-browser](https://github.com/vercel-labs/agent-browser)，并提供多 session、按需注入、远程 Chrome 隧道与 skill 安装。

> 状态：PRD 阶段。产品需求见 [docs/PRD.md](docs/PRD.md)。

## 计划中的命令

- `abx`：初始化、relay、watch、remote 隧道、agentcookie 包装、skill 安装、诊断
- `abw`：agent-browser wrapper（默认注入同步后的 cookie state，可关闭）
