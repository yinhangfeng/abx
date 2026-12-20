# 0010. 增加 crates.io 发布渠道

- 状态：已接受
- 日期：2026-12-21
- 相关：`docs/adr/0001-workspace-and-distribution.md`、`docs/adr/0009-npm-trusted-publisher.md`、`Cargo.toml`、`scripts/publish-cargo.sh`、`.github/workflows/release.yml`

## 背景

0001 决定先通过 npm 分发，暂不发 crates.io。abx 本身是 Rust 工具，面向 Rust 用户和 CI 环境时，`cargo install abx` 是更直接的安装方式；v0.2 发布前补齐 crates.io 渠道，与 npm、GitHub Release 并行。

## 决策

1. 从 v0.2.0 起向 crates.io 发布两个 crate：`abx-core`（纯逻辑库）与 `abx`（含 `abx`、`abw` 两个二进制）。暂不单独发布 `abw` crate。
2. 根 `Cargo.toml` 的 `[workspace.package].version` 是唯一版本来源；`abx` 对 `abx-core` 的依赖同时声明 `version` 与 `path`，发布时 Cargo 会去掉 `path`，确保两个包版本同步。
3. 发布包包含根 `README.md` 与 `LICENSE`；crate 内保留一份 `LICENSE` 供 `cargo package` 自动打入。
4. `release.yml` 在 `v*` tag 触发后增加 `publish-crates` job，调用 `scripts/publish-cargo.sh`；脚本校验 tag 与 workspace 版本一致后执行 `cargo publish --workspace`，由 Cargo 按依赖顺序发布并等待索引同步。认证使用仓库 Secret `CARGO_REGISTRY_TOKEN`。
5. npm 仍是主推荐安装方式；crates.io 与 GitHub Release 作为补充渠道。

## 后果

- 正面：Rust 用户可直接 `cargo install abx --version X.Y.Z --locked`；版本号与 npm 发布保持一致；`abx-core` 也可被其他 Rust 项目作为库依赖。
- 负面：需要额外维护 crates.io 账号与 `CARGO_REGISTRY_TOKEN`；crates.io 版本不可覆盖（只能 yank），发布前必须确认 tag 与版本号一致。
