#!/usr/bin/env bash
# 把已构建好的跨平台二进制打包并发布到 npm。
#
# 用法: scripts/publish-npm.sh <version> <dist-dir> [--dry-run]
#   dist-dir 结构：<platform>/{abx,abw}，platform 取 darwin-arm64/darwin-x64/linux-arm64/linux-x64。
# 认证：环境变量 NODE_AUTH_TOKEN（GitHub Actions 里来自 secrets.NPM_TOKEN）。
set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "用法: $0 <version> <dist-dir> [--dry-run]" >&2
  exit 2
fi
VERSION="$1"
DIST_DIR="$2"
DRY_RUN="${3:-}"
PUBLISH_FLAGS=(--access public)
if [[ "$DRY_RUN" == "--dry-run" ]]; then
  PUBLISH_FLAGS+=(--dry-run)
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

publish_dir() {
  (cd "$1" && npm publish "${PUBLISH_FLAGS[@]}")
}

# 1) 平台子包：每个只包含该平台的二进制，用 os/cpu 约束 npm 只装匹配的那一个。
for platform in darwin-arm64 darwin-x64 linux-arm64 linux-x64; do
  src="$DIST_DIR/$platform"
  if [[ ! -x "$src/abx" || ! -x "$src/abw" ]]; then
    echo "缺少平台产物: $src/{abx,abw}" >&2
    exit 1
  fi
  os="${platform%%-*}"
  cpu="${platform##*-}"
  pkgdir="$WORK/abx-cli-$platform"
  mkdir -p "$pkgdir/bin"
  cp "$src/abx" "$src/abw" "$pkgdir/bin/"
  chmod +x "$pkgdir/bin/abx" "$pkgdir/bin/abw"
  cat > "$pkgdir/package.json" <<JSON
{
  "name": "abx-cli-$platform",
  "version": "$VERSION",
  "description": "abx platform binary ($platform)",
  "license": "MIT",
  "repository": { "type": "git", "url": "git+https://github.com/yinhangfeng/abx.git" },
  "os": ["$os"],
  "cpu": ["$cpu"],
  "files": ["bin"]
}
JSON
  echo "== publish abx-cli-$platform@$VERSION =="
  publish_dir "$pkgdir"
done

# 2) 主包：JS shim + optionalDependencies 指向平台子包。
pkgdir="$WORK/abx-cli"
cp -R "$ROOT/npm/abx-cli" "$pkgdir"
node -e '
const fs = require("node:fs");
const p = process.argv[1];
const version = process.argv[2];
const pkg = JSON.parse(fs.readFileSync(p, "utf8"));
pkg.version = version;
for (const name of Object.keys(pkg.optionalDependencies || {})) {
  pkg.optionalDependencies[name] = version;
}
fs.writeFileSync(p, JSON.stringify(pkg, null, 2) + "\n");
' "$pkgdir/package.json" "$VERSION"
echo "== publish abx-cli@$VERSION =="
publish_dir "$pkgdir"
