# npm 包

| 包 | 作用 |
| --- | --- |
| `abx-cli` | 主包，提供 `abx` / `abw` 两个 bin，并通过 `optionalDependencies` 选择平台包 |
| `abx-cli-linux-x64` | Linux x64 预编译二进制 |
| `abx-cli-linux-arm64` | Linux arm64 预编译二进制 |
| `abx-cli-darwin-x64` | macOS x64 预编译二进制 |
| `abx-cli-darwin-arm64` | macOS arm64 预编译二进制 |

清单中的 `version` 字段是用于预留包名和配置 npm Trusted Publisher 的占位版本号；实际发布由 tag 触发的 `.github/workflows/release.yml` 构建二进制并写入 Cargo workspace 版本（预发布版本走 `alpha` 等 dist-tag，正式版本走 `latest`）。平台包 manifest 以 `npm/abx-cli-<platform>/package.json` 为源，发布脚本会在临时目录里写入版本号、复制根目录 `README.md` 作为 npm 包页说明（其中的相对图片路径会改写为 `raw.githubusercontent.com` 绝对地址），并放入本次构建的 `bin/abx` 与 `bin/abw`；主包同样附带根目录 `README.md`。
