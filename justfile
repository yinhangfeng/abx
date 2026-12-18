set shell := ["bash", "-euo", "pipefail", "-c"]

default:
    @just --list

# 安装/更新本地 harness 工具（rustup 组件 + cargo 子命令）
install-tools:
    rustup component add rustfmt clippy llvm-tools-preview
    cargo install --locked cargo-nextest cargo-deny typos-cli taplo-cli just

# 格式化
fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

# clippy：workspace 所有 target / feature，warning 视为 error
lint:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# 单元 + 集成测试（nextest；doctest 另跑）
test:
    cargo nextest run --workspace --all-features

test-doc:
    cargo test --workspace --doc

# 文档构建，rustdoc warning 视为 error
doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps

# 依赖审计 / 许可证 / 重复版本
deny:
    cargo deny check

typos:
    typos

taplo:
    taplo fmt --check

build:
    cargo build --workspace

# 完整校验链（提交前 / CI 使用）
check: fmt-check lint doc test test-doc deny typos taplo

ci: check

coverage:
    cargo llvm-cov --workspace --all-features --lcov --output-path lcov.info
