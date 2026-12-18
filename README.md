# abx

Agent Browser eXtension Kit — 把 Mac Chrome 的登录态（通过 [agentcookie](https://github.com/mvanhorn/agentcookie)）同步给远端机器上的 [agent-browser](https://github.com/vercel-labs/agent-browser)，并提供多 session、按需注入、远程 Chrome 隧道与 skill 安装。

> 状态：M0 工程脚手架（CLI 骨架 + harness 基建）。产品需求见 [docs/PRD.md](docs/PRD.md)，开发计划见 [docs/DEV_PLAN.md](docs/DEV_PLAN.md)，决策见 [docs/adr/](docs/adr/)，开发约定见 [AGENTS.md](AGENTS.md)。

## 两个命令

- `abx`：初始化、sync、watch、inject、relay、remote 隧道、agentcookie 包装、skill 安装、doctor/status
- `abw`：agent-browser wrapper（默认注入同步后的 cookie state，可 `--no-cookie-sync` 关闭；`--remote` 连接本地 Mac Chrome）

## 安装（规划）

npm 包名 `abx-cli`（`abx` / `abw` 两个 bin）：

```bash
npm install -g abx-cli
abx --version
```

## 本地开发

```bash
just check        # fmt-check → clippy → doc → nextest → doctest → deny → typos → taplo
just test
just lint
```
