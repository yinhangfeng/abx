//! CLI 行为测试：先覆盖 `--help` / `--version` 契约，后续里程碑再补充功能测试。

use std::process::Command;

#[test]
fn abx_help_lists_subcommands() {
    let out = Command::new(env!("CARGO_BIN_EXE_abx")).arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    for sub in [
        "init",
        "uninstall",
        "sync",
        "watch",
        "inject",
        "relay",
        "remote",
        "agentcookie",
        "skill",
        "doctor",
        "status",
    ] {
        assert!(stdout.contains(sub), "help 缺少子命令 {sub}: {stdout}");
    }
}

#[test]
fn abx_version_prints_package_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_abx")).arg("--version").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.trim(), format!("abx {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn abw_help_lists_wrapper_flags() {
    let out = Command::new(env!("CARGO_BIN_EXE_abw")).arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--no-cookie-sync"));
    assert!(stdout.contains("--remote"));
}

#[test]
fn abw_version_prints_package_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_abw")).arg("--version").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.trim(), format!("abw {}", env!("CARGO_PKG_VERSION")));
}
