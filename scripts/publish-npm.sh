#!/usr/bin/env bash
# 把已构建好的跨平台二进制打包并发布到 npm。
#
# 用法: scripts/publish-npm.sh <version> <dist-dir> [--dry-run]
#   dist-dir 结构：<platform>/{abx,abw}，platform 取 darwin-arm64/darwin-x64/linux-arm64/linux-x64。
#   dist-tag：稳定版默认为 latest；预发布版本（如 0.2.0-alpha.1）自动取首个 prerelease 标识（alpha）。
#             可用环境变量 NPM_DIST_TAG 覆盖。
# 认证：GitHub Actions 的 Trusted Publisher（OIDC，见 .github/workflows/release.yml）；
#       首次本地占位发布由维护者的 npm 登录态认证。
set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "用法: $0 <version> <dist-dir> [--dry-run]" >&2
  exit 2
fi
VERSION="$1"
DIST_DIR="$2"
DRY_RUN="${3:-}"
DIST_TAG="${NPM_DIST_TAG:-}"
if [[ -z "$DIST_TAG" ]]; then
  if [[ "$VERSION" == *-* ]]; then
    prerelease="${VERSION#*-}"
    DIST_TAG="${prerelease%%.*}"
  else
    DIST_TAG="latest"
  fi
fi
PUBLISH_FLAGS=(--access public --tag "$DIST_TAG")
if [[ "$DRY_RUN" == "--dry-run" ]]; then
  PUBLISH_FLAGS+=(--dry-run)
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

publish_dir() {
  (cd "$1" && npm publish "${PUBLISH_FLAGS[@]}")
}

# npm 包页无法解析仓库相对路径，复制 README 时把相对图片改写成 GitHub raw 绝对地址。
copy_readme() {
  node -e '
    const fs = require("node:fs");
    const [src, dest] = process.argv.slice(1);
    const base = "https://raw.githubusercontent.com/yinhangfeng/abx/main/";
    const markdown = fs.readFileSync(src, "utf8").replace(
      /!\[([^\]]*)\]\((?!https?:\/\/|data:|\/)([^)\s]+)([^)]*)\)/g,
      (_, alt, path, suffix) => `![${alt}](${base}${path.replace(/^\.\//, "")}${suffix})`,
    );
    fs.writeFileSync(dest, markdown);
  ' "$ROOT/README.md" "$1"
}

set_package_version() {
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
  ' "$1" "$2"
}

# 1) 平台子包：manifest 来自 npm/abx-cli-<platform>，二进制来自本次构建。
for platform in darwin-arm64 darwin-x64 linux-arm64 linux-x64; do
  src="$DIST_DIR/$platform"
  if [[ ! -f "$src/abx" || ! -f "$src/abw" ]]; then
    echo "缺少平台产物: $src/{abx,abw}" >&2
    exit 1
  fi
  manifest="$ROOT/npm/abx-cli-$platform/package.json"
  if [[ ! -f "$manifest" ]]; then
    echo "缺少平台包 manifest: $manifest" >&2
    exit 1
  fi
  pkgdir="$WORK/abx-cli-$platform"
  mkdir -p "$pkgdir/bin"
  cp "$manifest" "$pkgdir/package.json"
  copy_readme "$pkgdir/README.md"
  cp "$src/abx" "$src/abw" "$pkgdir/bin/"
  chmod +x "$pkgdir/bin/abx" "$pkgdir/bin/abw"
  set_package_version "$pkgdir/package.json" "$VERSION"
  echo "== publish abx-cli-$platform@$VERSION (dist-tag: $DIST_TAG) =="
  publish_dir "$pkgdir"
done

# 2) 主包：JS shim + optionalDependencies 指向平台子包。
pkgdir="$WORK/abx-cli"
cp -R "$ROOT/npm/abx-cli" "$pkgdir"
copy_readme "$pkgdir/README.md"
set_package_version "$pkgdir/package.json" "$VERSION"
echo "== publish abx-cli@$VERSION (dist-tag: $DIST_TAG) =="
publish_dir "$pkgdir"
