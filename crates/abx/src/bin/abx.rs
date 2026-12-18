//! `abx` 主命令：初始化、同步、watch、relay、remote 隧道、agentcookie 包装、skill 安装与诊断。
//!
//! 已实现 `init`、`uninstall`、`sync`、`relay`、`inject`、`watch`、`agentcookie`；
//! 其余子命令仍为命令行骨架，在后续里程碑实现。

use std::process::ExitCode;

use abx::agent_browser::AgentBrowser;
use abx::cdp::CdpInjector;
use abx::config::LoadedConfig;
use abx::inject::{
    InjectReport, inject_all_managed, inject_cdp_endpoint, inject_session, load_state_cookies,
};
use abx_core::parse_host_port;
use anyhow::Error;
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
        /// macOS source 角色的 sink URL（生成 source.yaml 用）。
        #[arg(long, value_name = "URL")]
        sink_url: Option<String>,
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
        /// 监听地址 host:port（也支持裸端口与 [ipv6]:port）。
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
    #[command(disable_help_flag = true, disable_version_flag = true)]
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
    match command {
        Command::Sync { force, json } => cmd_sync(force, json),
        Command::Relay { listen, target } => cmd_relay(listen, target),
        Command::Init { r#as, dry_run, sink_url } => cmd_init(r#as, dry_run, sink_url),
        Command::Uninstall { dry_run } => cmd_uninstall(dry_run),
        Command::Agentcookie { args } => cmd_agentcookie(&args),
        Command::Watch { interval, dry_run, json } => cmd_watch(interval, dry_run, json),
        Command::Inject { session, cdp, all_managed, no_sync, json } => {
            cmd_inject(session, cdp, all_managed, no_sync, json)
        }
        other => {
            let name = match &other {
                Command::Remote { .. } => "remote",
                Command::Skill { .. } => "skill",
                Command::Doctor { .. } => "doctor",
                Command::Status { .. } => "status",
                Command::Init { .. }
                | Command::Uninstall { .. }
                | Command::Agentcookie { .. }
                | Command::Sync { .. }
                | Command::Relay { .. }
                | Command::Watch { .. }
                | Command::Inject { .. } => unreachable!(),
            };
            eprintln!(
                "abx: `{name}` 尚未实现（M4 已实现 init、uninstall、sync、relay、inject、watch、agentcookie）"
            );
            ExitCode::from(1)
        }
    }
}

/// 统一的错误输出：`--json` 时向 stdout 打印 `{ "ok": false, "error": ... }`，否则写 stderr。
fn report_error(json: bool, err: &Error) -> ExitCode {
    let message = format!("{err:#}");
    if json {
        let envelope = serde_json::json!({ "ok": false, "error": message });
        println!("{envelope}");
    } else {
        eprintln!("abx: {message}");
    }
    ExitCode::from(1)
}

fn cmd_sync(force: bool, json: bool) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(json, &err),
    };
    let options = abx::sync::SyncOptions::from_loaded(&loaded, force);
    let outcome = match abx::sync::sync(&options) {
        Ok(outcome) => outcome,
        Err(err) => return report_error(json, &err),
    };
    if json {
        let envelope = serde_json::json!({ "ok": true, "data": outcome });
        println!("{envelope}");
    } else if !outcome.sidecar_exists {
        println!("sidecar 不存在：{}（跳过 sync，未生成 state）", outcome.sidecar_db.display());
    } else if !outcome.rebuilt {
        println!("state 已是最新：{}", outcome.state_path.display());
    } else if let Some(stats) = &outcome.stats {
        println!(
            "已重建 state：{}（共 {} 行，保留 {} 条，过期 {}，sealed {}，超上限丢弃 {}，{} 字节）",
            outcome.state_path.display(),
            stats.total,
            stats.kept,
            stats.expired,
            stats.sealed_skipped,
            stats.dropped_by_cap,
            stats.bytes
        );
    }
    ExitCode::SUCCESS
}

fn cmd_relay(listen: Option<String>, target: Option<String>) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => {
            eprintln!("abx relay: {err:#}");
            return ExitCode::from(1);
        }
    };
    let listen_text = listen.unwrap_or_else(|| loaded.config.relay.listen.clone());
    let target_text = target.unwrap_or_else(|| loaded.config.relay.target.clone());
    let listen_addr = match parse_host_port(&listen_text) {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("abx relay: 无效的 --listen 地址 `{listen_text}`：{err}");
            return ExitCode::from(2);
        }
    };
    let target_addr = match parse_host_port(&target_text) {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("abx relay: 无效的 --target 地址 `{target_text}`：{err}");
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("abx relay: 初始化异步运行时失败: {err}");
            return ExitCode::from(1);
        }
    };
    match runtime.block_on(abx::relay::run(&listen_addr, &target_addr)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("abx relay: {err:#}");
            ExitCode::from(1)
        }
    }
}

fn async_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("初始化异步运行时失败: {err}"))
}

fn cmd_inject(
    session: Option<String>,
    cdp: Option<String>,
    all_managed: bool,
    no_sync: bool,
    json: bool,
) -> ExitCode {
    let targets =
        usize::from(session.is_some()) + usize::from(cdp.is_some()) + usize::from(all_managed);
    if targets != 1 {
        eprintln!("abx inject: 必须且只能指定 --session、--cdp、--all-managed 之一");
        return ExitCode::from(2);
    }
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(json, &err),
    };
    let runtime = match async_runtime() {
        Ok(runtime) => runtime,
        Err(message) => {
            return report_error(json, &anyhow::anyhow!(message));
        }
    };
    runtime.block_on(async move {
        let injector = CdpInjector;
        if let Some(cdp) = cdp {
            let cookies = match load_state_cookies(&loaded, no_sync) {
                Ok(cookies) => cookies,
                Err(err) => return report_error(json, &err),
            };
            let mut report = InjectReport::default();
            inject_cdp_endpoint(&cdp, &cookies, &injector, &mut report).await;
            return finish_inject(&report, json);
        }
        let querier = match AgentBrowser::resolve(&loaded) {
            Ok(querier) => querier,
            Err(err) => return report_error(json, &err),
        };
        if let Some(session) = session {
            let cookies = match load_state_cookies(&loaded, no_sync) {
                Ok(cookies) => cookies,
                Err(err) => return report_error(json, &err),
            };
            let mut report = InjectReport::default();
            inject_session(&querier, &session, &cookies, &injector, &mut report).await;
            return finish_inject(&report, json);
        }
        match inject_all_managed(&loaded, no_sync, &querier, &injector).await {
            Ok(report) => finish_inject(&report, json),
            Err(err) => report_error(json, &err),
        }
    })
}

fn finish_inject(report: &InjectReport, json: bool) -> ExitCode {
    let ok = report.errors.is_empty();
    if json {
        let envelope = serde_json::json!({ "ok": ok, "data": report });
        println!("{envelope}");
    } else {
        for entry in &report.injected {
            let session = entry
                .session
                .as_deref()
                .map_or_else(|| "（手动端点）".to_string(), |s| format!("session `{s}`"));
            println!(
                "已注入 {session} → {}：{} 条 cookie（{} 块）",
                entry.target, entry.cookies, entry.chunks
            );
        }
        for skipped in &report.skipped {
            println!("跳过 session `{}`（{}）", skipped.session, skipped.reason);
        }
        for error in &report.errors {
            eprintln!("abx inject: [{}] {}", error.target, error.error);
        }
        if report.injected.is_empty() && report.skipped.is_empty() && report.errors.is_empty() {
            println!("没有需要注入的 session");
        }
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::from(1) }
}

fn cmd_watch(interval: Option<u64>, dry_run: bool, json: bool) -> ExitCode {
    let loaded: LoadedConfig = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(json, &err),
    };
    let interval_ms = interval.unwrap_or(loaded.config.watch.interval_ms);
    let querier = match AgentBrowser::resolve(&loaded) {
        Ok(querier) => querier,
        Err(err) => return report_error(json, &err),
    };
    let runtime = match async_runtime() {
        Ok(runtime) => runtime,
        Err(message) => {
            return report_error(json, &anyhow::anyhow!(message));
        }
    };
    let injector = CdpInjector;
    match runtime.block_on(abx::watch::run(
        &loaded,
        interval_ms,
        dry_run,
        json,
        &querier,
        &injector,
    )) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => report_error(json, &err),
    }
}

fn print_init_summary(summary: &abx::init::InitSummary) {
    let prefix = if summary.dry_run { "[dry-run] " } else { "" };
    for action in &summary.actions {
        println!("{prefix}{action}");
    }
    for warning in &summary.warnings {
        eprintln!("{prefix}警告: {warning}");
    }
}

fn cmd_init(role: Option<String>, dry_run: bool, sink_url: Option<String>) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let opts = abx::init::InitOptions { role, dry_run, sink_url };
    match abx::init::run_init(&loaded, &opts, &abx::system::RealSystem) {
        Ok(summary) => {
            print_init_summary(&summary);
            ExitCode::SUCCESS
        }
        Err(err) => report_error(false, &err),
    }
}

fn cmd_uninstall(dry_run: bool) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    match abx::init::run_uninstall(&loaded, dry_run, &abx::system::RealSystem) {
        Ok(summary) => {
            print_init_summary(&summary);
            ExitCode::SUCCESS
        }
        Err(err) => report_error(false, &err),
    }
}

fn cmd_agentcookie(args: &[String]) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let get_env = |key: &str| std::env::var(key).ok();
    let code = abx::agentcookie::proxy_args_exit_code(&loaded.paths, args, &get_env);
    ExitCode::from(code)
}
