//! `abx` 主命令：初始化、同步、watch、relay、remote 隧道、agentcookie 包装、skill 安装与诊断。
//!
//! M0 阶段仅提供命令行骨架与 `--help` / `--version`；各子命令在后续里程碑实现。

use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};

/// abx — sync Chrome logins to remote agent browsers (agentcookie + agent-browser kit).
#[derive(Debug, Parser)]
#[command(name = "abx", version, about, propagate_version = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

/// abx 子命令。
#[derive(Debug, Subcommand)]
enum Command {
    /// 本机/远端初始化（安装并托管 agentcookie、生成服务单元、安装 skill）。
    Init {
        /// 显式指定角色：`source` / `sink` / `sink-only` / `runner`。
        #[arg(long, value_name = "ROLE")]
        r#as: Option<String>,
        /// 只展示将要执行的动作，不落盘。
        #[arg(long)]
        dry_run: bool,
    },
    /// 撤销 abx 写入的 shim、服务单元与配置。
    Uninstall {
        /// 只展示将要撤销的内容。
        #[arg(long)]
        dry_run: bool,
    },
    /// 从 agentcookie sidecar 生成 storageState。
    Sync {
        /// 无条件重建。
        #[arg(long)]
        force: bool,
        /// 输出 JSON envelope。
        #[arg(long)]
        json: bool,
    },
    /// 常驻监听 sidecar 变化，并给 managed session 增量重注入 cookie。
    Watch {
        /// 轮询间隔（毫秒）。
        #[arg(long, value_name = "MS")]
        interval: Option<u64>,
        /// 只打印将要注入的 session，不实际注入。
        #[arg(long)]
        dry_run: bool,
        /// 输出 JSON envelope。
        #[arg(long)]
        json: bool,
    },
    /// 手动向指定 session / CDP 端点 / 全部 managed session 注入一次。
    Inject {
        /// 目标 agent-browser session 名。
        #[arg(long, conflicts_with_all = ["cdp", "all_managed"])]
        session: Option<String>,
        /// 任意 CDP 端点（ws:// 或 http://）。
        #[arg(long, conflicts_with = "all_managed")]
        cdp: Option<String>,
        /// 对注册表中全部 managed session 注入。
        #[arg(long)]
        all_managed: bool,
        /// 不刷新 state，直接使用现有 state 文件。
        #[arg(long)]
        no_sync: bool,
        /// 输出 JSON envelope。
        #[arg(long)]
        json: bool,
    },
    /// TCP 转发（远端对外地址:9999 → 127.0.0.1:9999）。
    Relay {
        /// 监听地址 host:port。
        #[arg(long, value_name = "HOST:PORT")]
        listen: Option<String>,
        /// 目标地址 host:port。
        #[arg(long, value_name = "HOST:PORT")]
        target: Option<String>,
    },
    /// 远程 Chrome 反向隧道与远端初始化。
    Remote {
        #[command(subcommand)]
        command: RemoteCommand,
    },
    /// 透传到托管的 agentcookie 二进制。
    Agentcookie {
        /// 原样传给 agentcookie 的参数。
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// 安装/卸载全局 agent-browser 改版 skill。
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
    },
    /// 诊断环境与链路。
    Doctor {
        /// 输出 JSON envelope。
        #[arg(long)]
        json: bool,
    },
    /// 输出状态摘要。
    Status {
        /// 输出 JSON envelope。
        #[arg(long)]
        json: bool,
    },
}

/// `abx remote` 子命令。
#[derive(Debug, Subcommand)]
enum RemoteCommand {
    /// 在 Mac 端启动带看护循环的 ssh -R 反向隧道。
    Up {
        #[arg(long, value_name = "SSH_HOST")]
        host: Option<String>,
        #[arg(long, value_name = "PORT")]
        port: Option<u16>,
    },
    /// 查看隧道状态。
    Status {
        #[arg(long, value_name = "SSH_HOST")]
        host: Option<String>,
        #[arg(long, value_name = "PORT")]
        port: Option<u16>,
        #[arg(long)]
        json: bool,
    },
    /// 停止隧道并清理 pid 文件。
    Down {
        #[arg(long, value_name = "SSH_HOST")]
        host: Option<String>,
        #[arg(long, value_name = "PORT")]
        port: Option<u16>,
    },
    /// 通过 SSH 在远端初始化 sink 侧（npm 安装 abx）。
    Setup {
        ssh_host: String,
        #[arg(long)]
        dry_run: bool,
    },
    /// 撤销远端 abx 初始化。
    Uninstall { ssh_host: String },
}

/// `abx skill` 子命令。
#[derive(Debug, Subcommand)]
enum SkillCommand {
    /// 安装改版 skill（默认覆盖 ~/.agents/skills/agent-browser）。
    Install {
        /// skill 目录名（默认 agent-browser）。
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// 覆盖已有 skill。
        #[arg(long)]
        force: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// 卸载改版 skill。
    Uninstall {
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let Some(command) = cli.command else {
        // 无子命令时打印帮助，退出码 2 与 clap 的参数用法错误一致。
        let mut cmd = Cli::command();
        let _ = cmd.print_help();
        println!();
        return ExitCode::from(2);
    };
    let name = match &command {
        Command::Init { .. } => "init",
        Command::Uninstall { .. } => "uninstall",
        Command::Sync { .. } => "sync",
        Command::Watch { .. } => "watch",
        Command::Inject { .. } => "inject",
        Command::Relay { .. } => "relay",
        Command::Remote { .. } => "remote",
        Command::Agentcookie { .. } => "agentcookie",
        Command::Skill { .. } => "skill",
        Command::Doctor { .. } => "doctor",
        Command::Status { .. } => "status",
    };
    eprintln!("abx: `{name}` 尚未实现（当前为 M0 工程脚手架）");
    ExitCode::from(1)
}
