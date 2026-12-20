#!/usr/bin/env bash
# 发布 abx-core 与 abx 到 crates.io。
#
# 用法: scripts/publish-cargo.sh [--dry-run]
# 认证：先执行 cargo login，或设置环境变量 CARGO_REGISTRY_TOKEN（GitHub Actions 里来自 secrets.CARGO_REGISTRY_TOKEN）。
# 说明：abx 依赖 abx-core，cargo publish --workspace 会按依赖顺序发布并等待索引同步。
set -euo pipefail

DRY_RUN=0
if [[ "${1:-}" == "--dry-run" ]]; then
  DRY_RUN=1
elif [[ $# -gt 0 ]]; then
  echo "用法: $0 [--dry-run]" >&2
  exit 2
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
if [[ -z "$VERSION" ]]; then
  echo "无法从 Cargo.toml 读取 workspace 版本" >&2
  exit 1
fi

if [[ -n "${GITHUB_REF_NAME:-}" && "${GITHUB_REF_NAME}" != "v${VERSION}" ]]; then
  echo "tag ${GITHUB_REF_NAME} 与 Cargo.toml 版本 v${VERSION} 不一致" >&2
  exit 1
fi

if [[ "$DRY_RUN" == "1" ]]; then
  echo "== dry-run abx-core + abx @ $VERSION =="
  cargo publish --workspace --dry-run --allow-dirty
else
  echo "== publish abx-core + abx @ $VERSION =="
  cargo publish --workspace
fi