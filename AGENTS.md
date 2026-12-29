# AGENTS.md — abx 开发约定

给协作的 AI agent 与人类开发者的工作手册。开始改动前先读 `docs/PRD.md` 与 `docs/adr/`。

## 项目一句话

`abx`（Rust，MIT）是 agent-browser 与内置 Chrome Cookie 读取器的组合工具：主命令 `abx`（初始化 / hub/node / connect / sync / watch / inject / cookie pull / cookie setup-keychain / skill 展示 / doctor / status / uninstall）；wrapper 命令 `abw`（包装 agent-browser，显式 `--state node:` / `--profile node:` 复用远端登录态，支持 `--cdp node://` 远程 Chrome 与 `--session-scope`）。

## 常用命令

| 命令 | 作用 |
| --- | --- |
| `just check` | 提交前完整校验链：fmt-check → clippy → doc → nextest → doctest → deny → typos → taplo |
| `just fmt` / `just fmt-check` | rustfmt |
| `just lint` | `cargo clippy --workspace --all-targets --all-features -- -D warnings` |
| `just test` | `cargo nextest run --workspace --all-features`（doctest 用 `just test-doc`） |
| `just deny` / `just typos` / `just taplo` | 依赖审计 / 拼写 / TOML 格式 |
| `just doc` / `just coverage` | 文档（`-D warnings`）/ llvm-cov 覆盖率 |

本地首次准备工具：

```bash
rustup component add rustfmt clippy
cargo install --locked cargo-nextest cargo-deny typos-cli taplo-cli just
# 或参考 .github/workflows/ci.yml 用 taiki-e/install-action 安装
```

## 目录结构

```
Cargo.toml            workspace 定义、workspace.dependencies、workspace.lints、cargo-dist 配置
crates/abx-core/      纯逻辑库（无 IO / 无进程 / 无网络）：cookie 模型、sidecar 映射、注册表、配置
crates/abx/           可执行 crate：src/bin/abx.rs（主命令）、src/bin/abw.rs（wrapper + `abw skill`）、tests/（CLI 集成测试）、skills/abx/SKILL.md（abx 自身 skill 正文；abw 的改版 agent-browser skill 由 skill.rs 从官方 stub 生成）
docs/PRD.md           产品需求（已实现的契约以 docs/design 或代码为准）
docs/adr/             架构决策记录
```

新增跨 crate 共享的依赖统一写进根 `Cargo.toml` 的 `[workspace.dependencies]`，成员用 `.workspace = true`。

## 编码约定

- **Rust 2024 edition**。`unsafe_code = "forbid"`。
- **Lint**：`clippy::all` + `clippy::pedantic`（workspace lints）；`unwrap_used` / `expect_used` / `dbg_macro` / `todo` / `unimplemented` 为 deny。
  - 测试代码里 `unwrap` / `expect` / `panic!` 允许（`clippy.toml` 已配 `allow-*-in-tests`）。
  - 确实需要压制时用 `#[expect(clippy::..., reason = "...")]`，不要用 `#[allow]`。
- **错误处理**：领域/模块级具名错误用 `thiserror`（如 `abx-core` 与 `abx` 内的 `chrome_cookie::KeychainError`）；二进制顶层用 `anyhow` 汇总并转成人类可读信息 + 退出码。
- **注释与文档**：对外文案/文档/提交信息中文；代码注释只在关键逻辑或易误读处添加。公共项写 `///` 文档注释。
- **测试**：纯逻辑单测在 `src/**` 的 `#[cfg(test)] mod tests`；CLI 行为测试在 `crates/abx/tests/*.rs`（用 `assert_cmd` 或 `std::process::Command` + `env!("CARGO_BIN_EXE_*")`）；JSON 输出可用 `insta` 快照。涉及真实时间的逻辑要能注入 `now`。
- **安全**：state / 注册表文件 `0600`、目录 `0700`；sidecar/Chrome Cookies 只读打开；日志不得输出 cookie 值或钥匙串密码；不再下载外部 agentcookie 二进制。
- **设计边界**：`abx-core` 保持纯函数、无副作用；进程、网络、文件系统、`systemctl`/`launchctl` 调用都放 `crates/abx`。
- **确定性**：watcher 轮询、超时、时钟通过参数/依赖注入，便于测试。

## Git 与发布

- 提交信息遵循 Conventional Commits（`feat:`、`fix:`、`docs:`、`chore:`、`refactor:`、`test:`、`ci:`）。
- 分支保护：`main` 通过 PR 合入。
- 版本号在根 `Cargo.toml` 的 `[workspace.package].version`；打 tag `vX.Y.Z` 触发 `.github/workflows/release.yml` 构建四平台 GitHub Release、通过 npm Trusted Publishing（OIDC，workflow `release.yml`，无需 `NPM_TOKEN`）发布 npm 包 `abx-cli` 与四个平台包，并发布 crates.io 的 `abx-core`/`abx`（配置 `CARGO_REGISTRY_TOKEN` 时执行）。
- 对外承诺的接口（storageState JSON、`--json` envelope、CLI 参数）变更需要同步更新 `docs/PRD.md` 与 `docs/adr/`。

## 禁止事项

- 不 fork、不内嵌修改 agent-browser 源码（只调用其二进制）；Chrome Cookie 读取为 abx 原生实现，不重新引入外部 agentcookie 依赖。
- 不发送遥测、不把 cookie 值写入日志或遥测。
- 不使用 `unsafe`；不引入未列入 `deny.toml` 白名单的许可证依赖；不添加 wildcard 版本依赖。
