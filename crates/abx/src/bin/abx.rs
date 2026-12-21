//! `abx` 主命令：初始化、同步、watch、relay、remote 隧道、agentcookie 包装、skill 安装与诊断。
//!
//! 已实现全部子命令：`init`、`uninstall`、`sync`、`relay`、`inject`、`watch`、`agentcookie`、
//! `remote`、`skill`、`doctor`、`status`。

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

/// `abx hub` 的审批管理子命令。
#[derive(Debug, Subcommand)]
enum HubAction {
    /// 列出等待本机 hub 审批的节点。
    Pending,
    /// 批准节点加入（批准后节点自动获取网络 token）。
    Approve {
        /// 节点 id。
        #[arg(value_name = "NODE_ID")]
        node_id: String,
    },
    /// 吊销节点（吊销后拒绝注册与重新加入）。
    Revoke {
        /// 节点 id。
        #[arg(value_name = "NODE_ID")]
        node_id: String,
    },
    /// 列出全部已登记节点及其状态。
    Nodes,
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
        /// hub/node 角色的节点 id（缺省取配置 `[node].id` 或主机名）。
        #[arg(long = "id", value_name = "ID")]
        node_id: Option<String>,
        /// hub/node 角色的监听地址（hub 默认 0.0.0.0:7940，node 默认 127.0.0.1:7940）。
        #[arg(long, value_name = "HOST:PORT")]
        listen: Option<String>,
        /// hub/node 角色的直连公告地址（缺省由 hub 使用来源 IP + 监听端口推断）。
        #[arg(long, value_name = "HOST:PORT")]
        advertise: Option<String>,
        /// node 角色要加入的 hub 地址。
        #[arg(long, value_name = "HOST:PORT")]
        hub: Option<String>,
        /// 节点网络共享 token（hub 首次未提供时自动随机生成；node 通常无需填写，审批后自动下发）。
        #[arg(long, value_name = "TOKEN")]
        token: Option<String>,
    },
    /// 运行 hub 节点（管理命令：`abx hub pending|approve|revoke|nodes`）。
    Hub {
        /// 管理子命令；省略时作为守护进程运行 hub。
        #[command(subcommand)]
        action: Option<HubAction>,
        /// 节点 id（缺省取配置 `[node].id`）。
        #[arg(long, value_name = "ID")]
        id: Option<String>,
        /// 监听地址（缺省取配置 `[node].listen`）。
        #[arg(long, value_name = "HOST:PORT")]
        listen: Option<String>,
        /// 注册/返回给其他节点的直连地址。
        #[arg(long, value_name = "HOST:PORT")]
        advertise: Option<String>,
        /// 共享 token（缺省取配置 `[node].token`）。
        #[arg(long, value_name = "TOKEN")]
        token: Option<String>,
    },
    /// 运行普通 node：监听直连请求并主动连接 hub 注册。
    Node {
        /// 节点 id（缺省取配置 `[node].id`）。
        #[arg(long, value_name = "ID")]
        id: Option<String>,
        /// 监听地址（缺省取配置 `[node].listen`）。
        #[arg(long, value_name = "HOST:PORT")]
        listen: Option<String>,
        /// 注册给 hub 的直连地址（缺省取配置 `[node].advertise`）。
        #[arg(long, value_name = "HOST:PORT")]
        advertise: Option<String>,
        /// hub 地址（缺省取配置 `[node].hub`）。
        #[arg(long, value_name = "HOST:PORT")]
        hub: Option<String>,
        /// 共享 token（缺省取配置 `[node].token`，通常由 hub 审批后自动写入）。
        #[arg(long, value_name = "TOKEN")]
        token: Option<String>,
    },
    /// 将本地端口经节点网络转发到目标 node 的指定端口。
    Connect {
        /// 目标节点 id。
        #[arg(long, value_name = "NODE_ID")]
        node: String,
        /// 目标节点端口（缺省使用 `remote.port` / 9222）。
        #[arg(long, value_name = "PORT")]
        remote: Option<u16>,
        /// 本地监听地址（缺省 `127.0.0.1:0`，由系统分配端口并打印实际地址）。
        #[arg(long, value_name = "HOST:PORT")]
        local: Option<String>,
        /// hub 地址（缺省取配置 `[node].hub`）。
        #[arg(long, value_name = "HOST:PORT")]
        hub: Option<String>,
        /// 共享 token（缺省取配置 `[node].token`）。
        #[arg(long, value_name = "TOKEN")]
        token: Option<String>,
        /// 处理一个连接后退出（测试/一次性用途）。
        #[arg(long)]
        once: bool,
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
        /// 只列出 managed session，不实际注入。
        #[arg(long)]
        dry_run: bool,
        /// 输出 JSON envelope。
        #[arg(long)]
        json: bool,
    },
    /// TCP 转发（远端对外地址:9999 → agentcookie sink 127.0.0.1:9998）。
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
        #[arg(long)]
        dry_run: bool,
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
        Command::Hub { action, id, listen, advertise, token } => {
            cmd_hub(action, id, listen, advertise, token)
        }
        Command::Node { id, listen, advertise, hub, token } => {
            cmd_node(id, listen, advertise, hub, token)
        }
        Command::Connect { node, remote, local, hub, token, once } => {
            cmd_connect(node, remote, local, hub, token, once)
        }
        Command::Sync { force, json } => cmd_sync(force, json),
        Command::Relay { listen, target } => cmd_relay(listen, target),
        Command::Init { r#as, dry_run, sink_url, node_id, listen, advertise, hub, token } => {
            cmd_init(InitCli { r#as, dry_run, sink_url, node_id, listen, advertise, hub, token })
        }
        Command::Uninstall { dry_run } => cmd_uninstall(dry_run),
        Command::Agentcookie { args } => cmd_agentcookie(&args),
        Command::Watch { interval, dry_run, json } => cmd_watch(interval, dry_run, json),
        Command::Inject { session, cdp, all_managed, no_sync, dry_run, json } => {
            cmd_inject(InjectCli { session, cdp, all_managed, no_sync, dry_run, json })
        }
        Command::Remote { command } => cmd_remote(command),
        Command::Skill { command } => cmd_skill(command),
        Command::Doctor { json } => cmd_doctor(json),
        Command::Status { json } => cmd_status(json),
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

fn require_flag_or_config(
    scope: &str,
    cli: Option<String>,
    cfg: Option<&str>,
    what: &str,
) -> Result<String, ExitCode> {
    if let Some(value) = cli.filter(|v| !v.trim().is_empty()) {
        return Ok(value);
    }
    if let Some(value) = cfg.map(str::trim).filter(|v| !v.is_empty()) {
        return Ok(value.to_string());
    }
    eprintln!("{scope}: 需要 {what}");
    Err(ExitCode::from(2))
}

fn runtime_or_exit(scope: &str) -> Result<tokio::runtime::Runtime, ExitCode> {
    async_runtime().map_err(|message| {
        eprintln!("{scope}: {message}");
        ExitCode::from(1)
    })
}

fn cmd_hub(
    action: Option<HubAction>,
    id: Option<String>,
    listen: Option<String>,
    advertise: Option<String>,
    token: Option<String>,
) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    if let Some(action) = action {
        return cmd_hub_action(&loaded, action);
    }
    let node_id = match require_flag_or_config(
        "abx hub",
        id,
        loaded.config.node.id.as_deref(),
        "--id 或配置 [node].id",
    ) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let listen_text = listen.unwrap_or_else(|| loaded.config.node.listen.clone());
    let token = match require_flag_or_config(
        "abx hub",
        token,
        Some(loaded.config.node.token.as_str()),
        "--token 或配置 [node].token",
    ) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let advertise =
        advertise.or_else(|| loaded.config.node.advertise.clone()).filter(|v| !v.trim().is_empty());
    let listen_hp = match parse_host_port(&listen_text) {
        Ok(hp) => hp,
        Err(err) => {
            eprintln!("abx hub: 无效的 --listen 地址 `{listen_text}`：{err}");
            return ExitCode::from(2);
        }
    };
    let runtime = match runtime_or_exit("abx hub") {
        Ok(runtime) => runtime,
        Err(code) => return code,
    };
    let allowed_ports = loaded.config.allowed_target_ports();
    let nodes_path = loaded.paths.hub_nodes_path();
    let token_path = Some(loaded.paths.config_path.clone());
    let result = runtime.block_on(async move {
        let addr = abx::tunnel::resolve_socket_addr(&listen_hp.to_string()).await?;
        abx::tunnel::run_hub(addr, node_id, token, advertise, allowed_ports, nodes_path, token_path)
            .await
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => report_error(false, &err),
    }
}

fn cmd_hub_action(loaded: &LoadedConfig, action: HubAction) -> ExitCode {
    use abx::tunnel::enroll::{self, EnrollmentStatus};

    let path = loaded.paths.hub_nodes_path();
    match action {
        HubAction::Pending => {
            let registry = match enroll::load(&path) {
                Ok(registry) => registry,
                Err(err) => return report_error(false, &err),
            };
            let pending: Vec<_> =
                registry.nodes.iter().filter(|r| r.status == EnrollmentStatus::Pending).collect();
            if pending.is_empty() {
                println!("没有等待审批的节点（注册表: {}）", path.display());
            } else {
                println!("等待审批的节点（{} 个）:", pending.len());
                for record in pending {
                    println!(
                        "  {}  地址={}  监听端口={}  申请时间={}",
                        record.node_id,
                        record.last_addr.as_deref().unwrap_or("-"),
                        record.listen_port,
                        record.created_at
                    );
                }
                println!("批准: abx hub approve <NODE_ID>");
            }
            ExitCode::SUCCESS
        }
        HubAction::Nodes => {
            let registry = match enroll::load(&path) {
                Ok(registry) => registry,
                Err(err) => return report_error(false, &err),
            };
            if registry.nodes.is_empty() {
                println!("尚未登记任何节点（注册表: {}）", path.display());
            } else {
                println!("已登记节点（{} 个）:", registry.nodes.len());
                for record in registry.nodes {
                    println!(
                        "  {}  {}  地址={}  监听端口={}",
                        record.node_id,
                        record.status.as_str(),
                        record.last_addr.as_deref().unwrap_or("-"),
                        record.listen_port
                    );
                }
            }
            ExitCode::SUCCESS
        }
        HubAction::Approve { node_id } => match enroll::approve_node(&path, &node_id) {
            Ok(previous) => {
                if previous == EnrollmentStatus::Approved {
                    println!("节点 {node_id} 已经是 approved 状态");
                } else if previous == EnrollmentStatus::Revoked {
                    println!("已重新批准节点 {node_id}（原状态 revoked）");
                } else {
                    println!("已批准节点 {node_id}");
                }
                println!("节点会在下次重试连接时自动获取 token 并上线（默认 30 秒内）");
                ExitCode::SUCCESS
            }
            Err(err) => report_error(false, &err),
        },
        HubAction::Revoke { node_id } => match enroll::revoke_node(&path, &node_id) {
            Ok(previous) => {
                println!("已吊销节点 {node_id}（原状态 {}）", previous.as_str());
                match abx::config::rotate_node_token(&loaded.paths.config_path) {
                    Ok(true) => {
                        println!("已轮换网络 token；其他已批准节点会在重连后自动重新获取 token");
                    }
                    Ok(false) => {
                        println!(
                            "未找到可轮换的 hub token（配置文件未初始化？）；仅拒绝该节点重新注册"
                        );
                    }
                    Err(err) => {
                        eprintln!("警告: 吊销已生效，但轮换网络 token 失败: {err:#}");
                    }
                }
                println!("该节点后续注册请求会被 hub 拒绝，在线连接会在 5 秒内断开");
                ExitCode::SUCCESS
            }
            Err(err) => report_error(false, &err),
        },
    }
}

fn cmd_node(
    id: Option<String>,
    listen: Option<String>,
    advertise: Option<String>,
    hub: Option<String>,
    token: Option<String>,
) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let node_id = match require_flag_or_config(
        "abx node",
        id,
        loaded.config.node.id.as_deref(),
        "--id 或配置 [node].id",
    ) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let listen_text = listen.unwrap_or_else(|| loaded.config.node.listen.clone());
    let token = token
        .or_else(|| Some(loaded.config.node.token.clone()).filter(|v| !v.trim().is_empty()))
        .unwrap_or_default();
    let node_key = loaded.config.node.node_key.clone().filter(|v| !v.trim().is_empty());
    if token.trim().is_empty() && node_key.is_none() {
        eprintln!(
            "abx node: 缺少节点凭据，请重新执行 `abx init --as node --hub <HOST:PORT>` 生成 node_key"
        );
        return ExitCode::from(2);
    }
    let hub_text = match require_flag_or_config(
        "abx node",
        hub,
        loaded.config.node.hub.as_deref(),
        "--hub 或配置 [node].hub",
    ) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let advertise =
        advertise.or_else(|| loaded.config.node.advertise.clone()).filter(|v| !v.trim().is_empty());
    let listen_hp = match parse_host_port(&listen_text) {
        Ok(hp) => hp,
        Err(err) => {
            eprintln!("abx node: 无效的 --listen 地址 `{listen_text}`：{err}");
            return ExitCode::from(2);
        }
    };
    let runtime = match runtime_or_exit("abx node") {
        Ok(runtime) => runtime,
        Err(code) => return code,
    };
    let allowed_ports = loaded.config.allowed_target_ports();
    let config_path = Some(loaded.paths.config_path.clone());
    let result = runtime.block_on(async move {
        let addr = abx::tunnel::resolve_socket_addr(&listen_hp.to_string()).await?;
        let hub_addr = abx::tunnel::resolve_socket_addr(&hub_text).await?;
        abx::tunnel::run_node(
            addr,
            node_id,
            token,
            node_key,
            advertise,
            hub_addr,
            allowed_ports,
            config_path,
        )
        .await
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => report_error(false, &err),
    }
}

fn cmd_connect(
    node: String,
    remote: Option<u16>,
    local: Option<String>,
    hub: Option<String>,
    token: Option<String>,
    once: bool,
) -> ExitCode {
    if node.trim().is_empty() {
        eprintln!("abx connect: --node 不能为空");
        return ExitCode::from(2);
    }
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let remote_port = remote.unwrap_or(loaded.config.remote.port);
    if remote_port == 0 {
        eprintln!("abx connect: --remote 端口不能为 0");
        return ExitCode::from(2);
    }
    let local_text = local.unwrap_or_else(|| "127.0.0.1:0".to_string());
    let local_hp = match parse_host_port(&local_text) {
        Ok(hp) => hp,
        Err(err) => {
            eprintln!("abx connect: 无效的 --local 地址 `{local_text}`：{err}");
            return ExitCode::from(2);
        }
    };
    let hub_text = match require_flag_or_config(
        "abx connect",
        hub,
        loaded.config.node.hub.as_deref(),
        "--hub 或配置 [node].hub",
    ) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let token = match require_flag_or_config(
        "abx connect",
        token,
        Some(loaded.config.node.token.as_str()),
        "--token 或配置 [node].token",
    ) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let runtime = match runtime_or_exit("abx connect") {
        Ok(runtime) => runtime,
        Err(code) => return code,
    };
    let result = runtime.block_on(async move {
        let hub_addr = abx::tunnel::resolve_socket_addr(&hub_text).await?;
        let local_addr = abx::tunnel::resolve_socket_addr(&local_hp.to_string()).await?;
        let listener = tokio::net::TcpListener::bind(local_addr)
            .await
            .map_err(|err| anyhow::anyhow!("监听本地地址 {local_addr} 失败: {err}"))?;
        let bound =
            listener.local_addr().map_err(|err| anyhow::anyhow!("获取本地监听地址失败: {err}"))?;
        println!("listening on {bound} → node {node}:{remote_port}（hub {hub_addr}）");
        abx::tunnel::serve_local_forwarder(listener, hub_addr, token, node, remote_port, once).await
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => report_error(false, &err),
    }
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

#[allow(clippy::struct_excessive_bools)]
struct InjectCli {
    session: Option<String>,
    cdp: Option<String>,
    all_managed: bool,
    no_sync: bool,
    dry_run: bool,
    json: bool,
}

fn cmd_inject(cli: InjectCli) -> ExitCode {
    let InjectCli { session, cdp, all_managed, no_sync, dry_run, json } = cli;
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
        match inject_all_managed(&loaded, no_sync, dry_run, &querier, &injector).await {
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
        for session in &report.would_inject {
            println!("将注入 session `{session}`（dry-run）");
        }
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

struct InitCli {
    r#as: Option<String>,
    dry_run: bool,
    sink_url: Option<String>,
    node_id: Option<String>,
    listen: Option<String>,
    advertise: Option<String>,
    hub: Option<String>,
    token: Option<String>,
}

fn cmd_init(cli: InitCli) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let opts = abx::init::InitOptions {
        role: cli.r#as,
        dry_run: cli.dry_run,
        sink_url: cli.sink_url,
        node_id: cli.node_id,
        listen: cli.listen,
        advertise: cli.advertise,
        hub: cli.hub,
        token: cli.token,
    };
    match abx::init::run_init(&loaded, &opts, &abx::system::RealSystem) {
        Ok(_summary) => ExitCode::SUCCESS,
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

fn cmd_remote(command: RemoteCommand) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    match command {
        RemoteCommand::Up { host, port } => {
            match abx::remote::up(
                &loaded,
                host,
                port,
                &abx::remote::probe_local_port,
                &abx::remote::RealSpawner,
                &abx::system::RealSystem,
            ) {
                Ok(outcome) => {
                    let status = &outcome.status;
                    let pid = status.pid.map_or_else(|| "?".to_string(), |p| p.to_string());
                    let host = status.host.as_deref().unwrap_or("?");
                    if outcome.already_running {
                        println!("隧道已在运行：pid={pid} host={host} port={}", status.port);
                    } else {
                        println!(
                            "已启动隧道：pid={pid} host={host} port={}\n日志: {}",
                            status.port,
                            status.log_path.display()
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => report_error(false, &err),
            }
        }
        RemoteCommand::Status { host, port, json } => {
            match abx::remote::status(&loaded, host, port, &abx::system::RealSystem) {
                Ok(status) => {
                    if json {
                        let envelope = serde_json::json!({ "ok": true, "data": status });
                        println!("{envelope}");
                    } else {
                        println!("running: {}", status.running);
                        println!(
                            "pid: {}",
                            status.pid.map_or_else(|| "-".to_string(), |p| p.to_string())
                        );
                        println!("host: {}", status.host.as_deref().unwrap_or("-"));
                        println!("port: {}", status.port);
                        println!("pidPath: {}", status.pid_path.display());
                        println!("logPath: {}", status.log_path.display());
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => report_error(json, &err),
            }
        }
        RemoteCommand::Down { host, port } => match abx::remote::down(&loaded, host, port) {
            Ok(outcome) => {
                if outcome.stopped {
                    let pid = outcome.pid.map_or_else(|| "?".to_string(), |p| p.to_string());
                    println!("已停止隧道：pid={pid}");
                } else {
                    println!("隧道未在运行");
                }
                ExitCode::SUCCESS
            }
            Err(err) => report_error(false, &err),
        },
        RemoteCommand::Setup { ssh_host, dry_run } => {
            match abx::remote::run_setup(&ssh_host, dry_run, &abx::system::RealSystem) {
                Ok(outcome) => {
                    let prefix = if outcome.dry_run { "[dry-run] " } else { "" };
                    for cmd in &outcome.commands {
                        println!("{prefix}{cmd}");
                    }
                    if let Some(version) = &outcome.node_version {
                        println!("远端 Node.js 版本：{version}");
                        println!("远端 abx init --as sink 已完成");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => report_error(false, &err),
            }
        }
        RemoteCommand::Uninstall { ssh_host } => {
            match abx::remote::run_remote_uninstall(&ssh_host, &abx::system::RealSystem) {
                Ok(stdout) => {
                    if !stdout.trim().is_empty() {
                        print!("{stdout}");
                    }
                    println!("远端卸载完成：{ssh_host}");
                    ExitCode::SUCCESS
                }
                Err(err) => report_error(false, &err),
            }
        }
    }
}

fn cmd_skill(command: SkillCommand) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    match command {
        SkillCommand::Install { name, force, dry_run } => {
            let opts = abx::skill::SkillInstallOptions { name: name.clone(), force, dry_run };
            match abx::skill::install(&loaded, &opts, None, &abx::system::RealSystem) {
                Ok(outcome) => {
                    if outcome.dry_run {
                        let skill_name =
                            name.unwrap_or_else(|| abx::skill::DEFAULT_SKILL_NAME.to_string());
                        let stub = abx::skill::find_official_stub(&loaded)
                            .unwrap_or_else(|| abx::skill::BUILTIN_STUB.to_string());
                        let content = abx::skill::transform_skill(&stub, &skill_name);
                        let lines = content.lines().count();
                        println!(
                            "[dry-run] 将写入 skill：{}（{} 行，{} 字节）",
                            outcome.path.display(),
                            lines,
                            content.len()
                        );
                        println!(
                            "[dry-run] 内容已改版为 abw 并包含「{}」章节",
                            abx::skill::EXTENSION_HEADING
                        );
                        if let Some(backup) = &outcome.backup {
                            println!("[dry-run] 覆盖前将备份到：{}", backup.display());
                        }
                    } else if outcome.changed {
                        println!("已安装 skill：{}", outcome.path.display());
                        if let Some(backup) = &outcome.backup {
                            println!("旧文件已备份：{}", backup.display());
                        }
                    } else {
                        println!("skill 已是最新：{}", outcome.path.display());
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => report_error(false, &err),
            }
        }
        SkillCommand::Uninstall { name, dry_run } => {
            match abx::skill::uninstall(&loaded, name.as_deref(), dry_run, &abx::system::RealSystem)
            {
                Ok(outcome) => {
                    let prefix = if outcome.dry_run { "[dry-run] " } else { "" };
                    if !outcome.changed {
                        println!("{prefix}未发现已安装的 skill：{}", outcome.path.display());
                    } else if let Some(restored) = &outcome.restored_from {
                        println!(
                            "{prefix}已恢复 skill 备份：{} → {}",
                            restored.display(),
                            outcome.path.display()
                        );
                    } else {
                        println!("{prefix}已删除 skill：{}", outcome.path.display());
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => report_error(false, &err),
            }
        }
    }
}

fn cmd_doctor(json: bool) -> ExitCode {
    let (loaded, load_error) = match abx::config::load_lenient() {
        Ok(pair) => pair,
        Err(err) => return report_error(json, &err),
    };
    let report = abx::doctor::run_doctor_with(
        &loaded,
        load_error.as_deref(),
        &abx::system::RealSystem,
        &abx::remote::probe_local_port,
    );
    let ok = !report.has_fail();
    if json {
        let envelope = serde_json::json!({ "ok": ok, "data": report });
        println!("{envelope}");
    } else {
        for check in &report.checks {
            let label = match check.status {
                abx::doctor::CheckStatus::Ok => "ok",
                abx::doctor::CheckStatus::Warn => "warn",
                abx::doctor::CheckStatus::Fail => "fail",
            };
            println!("[{label}] {}: {}", check.name, check.detail);
        }
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::from(1) }
}

fn cmd_status(json: bool) -> ExitCode {
    let (loaded, _load_error) = match abx::config::load_lenient() {
        Ok(pair) => pair,
        Err(err) => return report_error(json, &err),
    };
    let report = abx::status::collect(&loaded, &abx::system::RealSystem);
    if json {
        let envelope = serde_json::json!({ "ok": true, "data": report });
        println!("{envelope}");
    } else {
        print_file_status("state", &report.state);
        print_file_status("sidecar", &report.sidecar);
        println!(
            "registry: {} 个 session（{} 个活跃 managed）",
            report.registry.entries, report.registry.active_managed
        );
        match &report.last_inject {
            Some(w) => println!(
                "lastInject: at={} sessions={} cookies={}",
                w.last_inject_at, w.sessions, w.cookies
            ),
            None => println!("lastInject: -"),
        }
        if report.remote.running {
            println!(
                "remote: 运行中 pid={} host={} port={}",
                report.remote.pid.unwrap_or(0),
                report.remote.host.as_deref().unwrap_or("?"),
                report.remote.port
            );
        } else {
            println!("remote: 未运行（port {}）", report.remote.port);
        }
        println!(
            "skill: {}（{}）",
            if report.skill.installed { "已安装" } else { "未安装" },
            report.skill.path.display()
        );
        println!(
            "node: id={} listen={} hub={} token={} node_key={}",
            report.node.id.as_deref().unwrap_or("-"),
            report.node.listen,
            report.node.hub.as_deref().unwrap_or("-"),
            if report.node.has_token { "已配置" } else { "未配置" },
            if report.node.has_node_key { "已配置" } else { "未配置" }
        );
    }
    ExitCode::SUCCESS
}

fn print_file_status(label: &str, status: &abx::status::FileStatus) {
    if !status.exists {
        println!("{label}: 不存在（{}）", status.path.display());
        return;
    }
    let count = status.count.map_or_else(|| "-".to_string(), |c| c.to_string());
    let mtime = status.modified_at.map_or_else(|| "-".to_string(), |t| t.to_string());
    println!("{label}: count={count} mtime={mtime}（{}）", status.path.display());
}
