//! `abw`：agent-browser 的 wrapper。默认先同步 cookie 再注入 `--state`，可关闭。
//!
//! M0 阶段仅提供参数骨架与 `--help` / `--version`；参数注入与进程转发在 M3 实现。

use std::process::ExitCode;

use clap::{CommandFactory, Parser};

/// abw — agent-browser wrapper（带 abx cookie 同步；默认注入 --state）。
#[derive(Debug, Parser)]
#[command(
    name = "abw",
    version,
    about = "agent-browser wrapper: syncs cookies from agentcookie and injects --state by default",
    disable_help_flag = false
)]
struct Cli {
    /// 关闭 cookie 同步：不刷新 state、不注入 --state，并让该 session 不被 watcher 注入。
    #[arg(long)]
    no_cookie_sync: bool,
    /// 连接 Mac 上的 Chrome：展开为 `--cdp <PORT> --pin-tab`（默认端口 9222 或 `ABX_REMOTE_PORT`）。
    #[arg(long, value_name = "PORT", num_args = 0..=1, default_missing_value = "")]
    remote: Option<String>,
    /// 其余参数原样透传给 agent-browser。
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.args.is_empty() {
        let mut cmd = Cli::command();
        let _ = cmd.print_help();
        println!();
        return ExitCode::from(2);
    }
    eprintln!("abw: agent-browser wrapper 尚未实现（当前为 M0 工程脚手架）");
    ExitCode::from(1)
}
