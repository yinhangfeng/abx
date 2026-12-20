# 0001. Rust workspace 结构、工具链 harness 与 npm 优先分发

- 状态：已接受
- 日期：2026-12-18
- 相关：`docs/PRD.md`、`Cargo.toml`、`.github/workflows/ci.yml`

## 背景

abx 从 TypeScript 原型（devkit 里的 `packages/abk`）重新开始为独立的 Rust 仓库 `yinhangfeng/abx`，目标：单二进制分发、跨平台、低依赖门槛；先通过 npm 触达 agent 用户。

## 决策

1. **Cargo workspace**：`crates/abx-core`（纯逻辑库，无 IO/网络/进程）+ `crates/abx`（可执行 crate，产出 `abx` 与 `abw` 两个 bin）。
2. **License**：MIT。
3. **异步运行时**：tokio（CDP WebSocket、watch、relay、子进程信号处理）。
4. **Lint**：workspace lints 启用 `clippy::all` + `clippy::pedantic`；`unwrap_used`/`expect_used`/`dbg_macro`/`todo`/`unimplemented` 为 deny；测试豁免（`clippy.toml`）；Rust edition 2024；禁止 unsafe。
5. **harness**：rustfmt、clippy、cargo-nextest、cargo-deny、typos、taplo、cargo-llvm-cov、`just check` 统一入口、GitHub Actions CI（Ubuntu + macOS）、Dependabot/Renovate 依赖更新、`AGENTS.md` + ADR + issue/PR 模板。
6. **分发**：先发 npm。npm 上裸名 `abx`（0.0.0 占位）与 `abw` 已被占用，因此 npm 包名为 `abx-cli`，提供 bins `abx`、`abw`。tag `v*` 触发 `.github/workflows/release.yml`：按 4 个平台构建 release 二进制，生成平台子包（`abx-cli-<platform>`，含 `os`/`cpu` 约束）与主包 `abx-cli`（bin 为 JS shim，通过 optionalDependencies 选平台包），用 `NPM_TOKEN` 发布到 npm；同时把二进制 tarball 与 sha256 上传 GitHub Release。暂不发 crates.io（v0.2.0 起由 ADR 0010 补充 crates.io 渠道）。

## 备选方案与放弃原因

- 单 crate：初期简单，但纯逻辑与系统集成混在一起难以测试/复用；workspace 起步成本低。
- `clap` 之外的手写解析：`abw` 需要与 agent-browser 的参数高度透传，先手写/后评估；`abx` 用 clap derive。
- 先发 crates.io：目标用户是已有 npm/Node 环境的 agent 用户，npm 触达更直接；crates.io 发布可以后续再加。
- 双许可 MIT OR Apache-2.0：用户选择 MIT，保持简单。

## 后果

- 正面：单二进制、强校验、跨平台 CI、npm 一键安装。
- 负面：npm 包名用 `abx-cli`（非裸名 `abx`）；发布工作流需要维护 `NPM_TOKEN`；`abx-core`/`abx` 拆分需要维护两个 manifest。
