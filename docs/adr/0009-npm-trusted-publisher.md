# 0009. npm Trusted Publisher 与首次占位发布

- 状态：已接受
- 日期：2026-12-21
- 相关：`docs/adr/0001-workspace-and-distribution.md`、`.github/workflows/release.yml`、`scripts/publish-npm.sh`

## 背景

npm 要求包已存在才能配置 Trusted Publisher。此前发布脚本和文档使用仓库 Secret `NPM_TOKEN`；本机与 CI 都不应长期保存可发布所有包的 npm 凭据。

## 决策

1. **首次引导发布**：在配置 Trusted Publisher 前，由维护者本地登录 npm 发布一次 `0.0.1-alpha` 占位版本，包括主包 `abx-cli` 与四个平台包 `abx-cli-<os>-<arch>`。主包提供 `abx` / `abw` 两个 bin，并通过 `optionalDependencies` 以完全相同版本选择平台包；平台包用 `os` / `cpu` 约束目标平台。占位版本不含真实二进制。
2. **后续 OIDC 发布**：五个包均把 `release.yml` 配为 GitHub Actions Trusted Publisher（仓库 `yinhangfeng/abx`，允许 `npm publish`）。`release.yml` 的 `publish` job 申请 `id-token: write`，移除 `NPM_TOKEN` 与 `NODE_AUTH_TOKEN`，并使用自带 npm 11.5.1+ 的 Node.js 24。
3. **manifest 同源**：平台包 manifest 放在 `npm/abx-cli-<platform>/package.json`；`scripts/publish-npm.sh` 复制该 manifest 到临时目录、写入 tag 对应版本，再放入本次构建的 `bin/abx` 与 `bin/abw`。

## 备选方案与放弃原因

- 继续使用 `NPM_TOKEN`：需要长期维护可写仓库 Secret，凭据可被复制和滥用，无法利用 npm 的 OIDC 与自动 provenance。
- 只在 npm 网页上填 Trusted Publisher 而不改 workflow：没有 `id-token: write` 时 OIDC 发布不会成功。
- 平台包 manifest 在脚本里用 heredoc 生成：与 npm 上占位包的元数据容易漂移，改为仓库内 manifest 单一来源。

## 后果

- 正面：后续 tag 发布不需要 npm 发布 token；发布身份绑定仓库与 workflow，凭据暴露面更小。
- 负面：必须先在 npm 网页／CLI 为每个包完成一次 Trusted Publisher 引导；仓库目前为 private，npm 不会生成 provenance，仓库转为 public 后 OIDC 发布会自动附带 provenance。
