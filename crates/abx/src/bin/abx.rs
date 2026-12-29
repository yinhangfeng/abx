//! `abx` 主命令：初始化、同步、watch、节点网络、Chrome Cookie 钥匙串授权、abx skill 展示与诊断。
//!
//! 已实现全部子命令：`init`、`uninstall`、`sync`、`hub`、`node`、`connect`、`inject`、`watch`、
//! `cookie`、`skill`、`doctor`、`status`（隐藏的 `agentcookie` 仅保留弃用的 setup 别名）。

#![allow(clippy::similar_names)]

use std::io::IsTerminal;
use std::process::ExitCode;

use abx::agent_browser::AgentBrowser;
use abx::cdp::CdpInjector;
use abx::config::LoadedConfig;
use abx::inject::{
    InjectReport, inject_all_managed, inject_cdp_endpoint, inject_session,
    load_state_cookies_for_source,
};
use abx_core::net::AddrError;
use abx_core::parse_host_port;
use anyhow::Error;
use clap::{CommandFactory, Parser, Subcommand};

/// abx — sync Chrome logins to remote agent browsers (native Chrome cookie reader + agent-browser kit).
#[derive(Debug, Parser)]
#[command(
    name = "abx",
    version,
    about,
    propagate_version = true,
    after_help = "获取 abx 操作说明：abx skill show（只读输出 abx 自身 skill）"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

/// `abx hub` 的审批管理子命令。
#[derive(Debug, Subcommand)]
enum HubAction {
    /// 修改 hub 显示名（稳定 uid、密钥、审批与已绑定连接不变）。
    Rename {
        /// 新的 hub 显示名（网络内唯一，不能与已登记成员节点重名）。
        new_id: String,
    },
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

/// `abx node hub` 子命令：管理 node 连接的多个 hub（仅连接关系，资源授权在 peer 中配置）。
#[derive(Debug, Subcommand)]
enum NodeHubAction {
    /// 添加一个上游 hub；默认不向该 hub 推送 cookie。
    ///
    /// 如需同步，在 source 上执行 `abx node peer set <peer> --send-cookie on`。
    Add {
        /// hub 地址（`host[:port]`；省略端口时使用默认端口 7940）。
        /// 节点会先向 hub 握手读取其当前显示名与稳定 uid，再写入配置。
        address: String,
    },
    /// 列出已配置的 hub。
    List {
        /// 输出 JSON envelope。
        #[arg(long)]
        json: bool,
    },
    /// 移除一个 hub（同时移除经由它路由的 peer 条目）。
    Remove {
        /// hub 选择器：uid、当前显示名或地址（同名多 hub 时需 uid 或地址）。
        name: String,
    },
}

/// `abx node peer` 子命令：统一管理 cookie 出站授权与 Chrome 入站授权。
#[derive(Debug, Subcommand)]
enum NodePeerAction {
    /// 列出所有对端及其 `send_cookie` / `allow_chrome` 状态。
    List {
        /// 输出 JSON envelope。
        #[arg(long)]
        json: bool,
    },
    /// 添加一个对端（默认 `send_cookie=off`、`allow_chrome=off`，按需开启）。
    Add {
        /// 本机内唯一的对端名称。
        name: String,
        /// 对端节点，格式 `<hub>/<node_id>`；单 hub 节点或 hub 自身可只写 `<node_id>`。
        target: String,
        /// 是否向该对端推送 cookie（on / off；默认 off）。
        #[arg(long = "send-cookie", value_name = "on|off")]
        send_cookie: Option<String>,
        /// 是否允许该对端访问本机 Chrome（on / off；默认 off）。
        #[arg(long = "allow-chrome", value_name = "on|off")]
        allow_chrome: Option<String>,
    },
    /// 移除一个对端。
    Remove {
        /// 对端名称。
        name: String,
    },
    /// 启用该 peer 条目（同时生效 `send_cookie` 与 `allow_chrome`）。
    On {
        /// 对端名称。
        name: String,
    },
    /// 停用该 peer 条目。
    Off {
        /// 对端名称。
        name: String,
    },
    /// 修改对端的 `send_cookie` / `allow_chrome` 权限。
    Set {
        /// 对端名称。
        name: String,
        /// 是否向该对端推送 cookie（on / off）。
        #[arg(long = "send-cookie", value_name = "on|off")]
        send_cookie: Option<String>,
        /// 是否允许该对端访问本机 Chrome（on / off）。
        #[arg(long = "allow-chrome", value_name = "on|off")]
        allow_chrome: Option<String>,
    },
}

/// `abx node` 子命令。
#[derive(Debug, Subcommand)]
enum NodeAction {
    /// 修改本机节点显示名（稳定 uid、密钥、审批与 peer 绑定不变）。
    Rename {
        /// 新的节点显示名（在 hub 网络内唯一，不能使用保留名 `hub`）。
        new_id: String,
    },
    /// 查看或设置本机节点说明（展示给 agent / hub 管理员，帮助选择 cookie source）。
    Describe {
        /// 新的说明文本；省略时只查看当前说明。
        text: Option<String>,
        /// 清空说明。
        #[arg(long, conflicts_with = "text")]
        clear: bool,
    },
    /// 管理 node 连接的 hub。
    Hub {
        #[command(subcommand)]
        action: NodeHubAction,
    },
    /// 管理统一的对端授权表（`send_cookie` / `allow_chrome`）。
    Peer {
        #[command(subcommand)]
        action: NodePeerAction,
    },
    /// 查看或设置本机 Chrome / 远程端口的入站访问策略（all / allowlist）。
    ChromeAccess {
        /// `all` 或 `allowlist`；省略时仅查看当前值。
        mode: Option<String>,
    },
}

/// `abx cookie` 子命令。
#[derive(Debug, Subcommand)]
enum CookieAction {
    /// 请求 source 立即补推快照（pull 语义，数据仍走现有 push 通道）。
    Pull {
        /// source 节点选择器（稳定 uid 或显示名）。
        #[arg(long, value_name = "NODE", value_parser = parse_node_selector)]
        node: String,
        /// 指定 hub（uid、显示名或地址；多 hub 时可省略，按配置顺序尝试）。
        #[arg(long, value_name = "HUB")]
        hub: Option<String>,
        /// 只更新 meta，不重建 state/sidecar。
        #[arg(long)]
        no_sync: bool,
        /// 输出 JSON envelope。
        #[arg(long)]
        json: bool,
    },
    /// 验证 Chrome Cookie 导出并完成所需的钥匙串/系统 keyring 授权。
    #[command(
        long_about = "一次性验证 Chrome Cookie 导出并完成所需的钥匙串/系统 keyring 授权：\n\n  macOS：为 Chrome Safe Storage 设置 apple-tool partition（会提示输入一次登录密码），再验证本机 Chrome Cookie 导出；\n  Linux：无需输入登录密码，直接验证当前 Secret Service/keyring 可读并执行一次导出（v10/basic 不依赖 keyring）；\n  成功后写入恢复状态，解除后台 source 导出暂停。\n\n登录密码仅用于本次 macOS 授权，不会保存；不要在脚本或聊天中写入密码。"
    )]
    SetupKeychain,
}

/// abx 子命令。
#[derive(Debug, Subcommand)]
enum Command {
    /// 初始化本机为节点网络 hub / node，并自动配置 cookie 同步。
    Init {
        /// 显式指定角色：`hub` / `node`（缺省为 `node`；hub 通常只需执行一次）。
        #[arg(long, value_name = "ROLE")]
        r#as: Option<String>,
        /// 只展示将要执行的动作，不落盘。
        #[arg(long)]
        dry_run: bool,
        /// 节点 id（缺省取配置 `[node].id` 或主机名）。
        #[arg(long = "id", value_name = "ID")]
        node_id: Option<String>,
        /// 节点说明（展示在 `abw nodes` / `abx hub nodes`，帮助 agent 选择 cookie source）。
        #[arg(long, value_name = "TEXT")]
        description: Option<String>,
        /// 监听地址（hub 默认 0.0.0.0:7940，node 默认 127.0.0.1:7940）。
        #[arg(long, value_name = "HOST:PORT")]
        listen: Option<String>,
        /// 直连公告地址（缺省由 hub 使用来源 IP + 监听端口推断）。
        #[arg(long, value_name = "HOST:PORT")]
        advertise: Option<String>,
        /// 覆盖自动选择的 cookie 同步角色：`source` / `sink` / `off`
        /// （默认 hub 和 Linux node 为 sink，macOS node 为 source）。
        #[arg(long, value_name = "ROLE")]
        cookie_sync: Option<String>,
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
    },
    /// 运行普通 node：监听直连请求并同时连接所有已配置 hub（`abx node hub ...` 管理 hub）。
    Node {
        /// 管理子命令；省略时作为守护进程运行 node。
        #[command(subcommand)]
        action: Option<NodeAction>,
        /// 节点 id（缺省取配置 `[node].id`）。
        #[arg(long, value_name = "ID")]
        id: Option<String>,
        /// 监听地址（缺省取配置 `[node].listen`）。
        #[arg(long, value_name = "HOST:PORT")]
        listen: Option<String>,
        /// 注册给 hub 的直连地址（缺省取配置 `[node].advertise`）。
        #[arg(long, value_name = "HOST:PORT")]
        advertise: Option<String>,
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
        /// hub 名称或地址（仅配置一个 hub 时可省略）。
        #[arg(long, value_name = "NAME|HOST:PORT")]
        hub: Option<String>,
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
    /// 从 sink 的 sidecar 生成 storageState。
    Sync {
        /// 指定 cookie source（缺省使用 sink 的默认 source）。
        #[arg(long, value_name = "SOURCE")]
        source: Option<String>,
        /// 无条件重建。
        #[arg(long)]
        force: bool,
        /// 输出 JSON envelope。
        #[arg(long)]
        json: bool,
    },
    /// 管理跨节点 Cookie 快照（pull）。
    Cookie {
        #[command(subcommand)]
        action: CookieAction,
    },
    /// 常驻监听 sidecar 变化，并给 managed session 增量重注入 cookie。
    Watch {
        /// 只监听指定 source 的快照（缺省使用默认 source）。
        #[arg(long, value_name = "SOURCE")]
        source: Option<String>,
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
        /// 使用指定 source 的快照（缺省使用默认 source）。
        #[arg(long, value_name = "SOURCE")]
        source: Option<String>,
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
    /// （已弃用）仅兼容旧 `abx agentcookie setup` 调用，请使用 `abx cookie setup-keychain`。
    #[command(hide = true, disable_help_flag = true, disable_version_flag = true)]
    Agentcookie {
        /// 仅接受 setup / wizard set-keychain-access（及 --help）。
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// 查看 abx 自身 skill（只读展示，不安装）。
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

/// `abx skill` 子命令：只读展示 abx 自身 skill。
#[derive(Debug, Subcommand, Clone, Copy)]
enum SkillCommand {
    /// 输出 abx 自身 skill 的完整 SKILL.md 内容（不写文件）。
    Show {
        /// 输出 JSON envelope（含 name / source / content）。
        #[arg(long)]
        json: bool,
    },
}

fn warn_deprecated_agentcookie_env() {
    let present: Vec<&str> = ["ABX_AGENTCOOKIE", "ABX_AGENTCOOKIE_MIRROR", "ABX_AGENTCOOKIE_ASSET"]
        .into_iter()
        .filter(|key| std::env::var_os(key).is_some())
        .collect();
    if !present.is_empty() {
        eprintln!(
            "警告: 检测到已废弃环境变量 {}；abx 已内置 Chrome Cookie 读取器并将忽略这些变量，可从环境配置中移除。",
            present.join(", ")
        );
    }
}

fn main() -> ExitCode {
    warn_deprecated_agentcookie_env();
    let cli = Cli::parse();
    let Some(command) = cli.command else {
        // 无子命令时打印帮助，退出码 2 与 clap 的参数用法错误一致。
        let mut cmd = Cli::command();
        let _ = cmd.print_help();
        println!();
        return ExitCode::from(2);
    };
    match command {
        Command::Hub { action, id, listen, advertise } => cmd_hub(action, id, listen, advertise),
        Command::Node { action, id, listen, advertise } => match action {
            Some(NodeAction::Rename { new_id }) => cmd_node_rename(&new_id),
            Some(NodeAction::Describe { text, clear }) => cmd_node_describe(text.as_deref(), clear),
            Some(NodeAction::Hub { action }) => cmd_node_hub(action),
            Some(NodeAction::Peer { action }) => cmd_node_peer(action),
            Some(NodeAction::ChromeAccess { mode }) => cmd_node_chrome_access(mode.as_deref()),
            None => cmd_node(id, listen, advertise),
        },
        Command::Connect { node, remote, local, hub, once } => {
            cmd_connect(node, remote, local, hub, once)
        }
        Command::Sync { source, force, json } => cmd_sync(source.as_deref(), force, json),
        Command::Cookie { action } => match action {
            CookieAction::Pull { node, hub, no_sync, json } => {
                cmd_cookie_pull(&node, hub.as_deref(), no_sync, json)
            }
            CookieAction::SetupKeychain => cmd_cookie_setup_keychain(),
        },
        Command::Init { r#as, dry_run, node_id, description, listen, advertise, cookie_sync } => {
            cmd_init(InitCli {
                r#as,
                dry_run,
                node_id,
                description,
                listen,
                advertise,
                cookie_sync,
            })
        }
        Command::Uninstall { dry_run } => cmd_uninstall(dry_run),
        Command::Agentcookie { args } => cmd_agentcookie(&args),
        Command::Watch { source, interval, dry_run, json } => {
            cmd_watch(source.as_deref(), interval, dry_run, json)
        }
        Command::Inject { source, session, cdp, all_managed, no_sync, dry_run, json } => {
            cmd_inject(InjectCli { source, session, cdp, all_managed, no_sync, dry_run, json })
        }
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
) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    if let Some(action) = action {
        return cmd_hub_action(&loaded, action);
    }
    // 旧版 hub 配置没有 role / node_key：启动前补齐并保留 id、listen、token 与 peers。
    if let Err(err) = abx::config::ensure_hub_startup(&loaded.paths.config_path) {
        return report_error(false, &err);
    }
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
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
    let Some(hub_uid) = loaded.config.node.resolved_uid() else {
        eprintln!("abx hub: 无法确定本节点稳定 uid，请执行 `abx init --as hub`");
        return ExitCode::from(2);
    };
    let token = loaded.config.node.network_token.trim().to_string();
    if token.is_empty() {
        eprintln!("abx hub: 尚未初始化节点网络 token，请先执行 `abx init --as hub`");
        return ExitCode::from(2);
    }
    let hub_key_hash = match abx::node_client::hub_self_key_hash(&loaded.config.node) {
        Ok(hash) => hash,
        Err(err) => {
            eprintln!("abx hub: {err}");
            return ExitCode::from(2);
        }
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
    let cookie_home = Some(loaded.paths.home.clone());
    let result = runtime.block_on(async move {
        let addr = abx::tunnel::resolve_socket_addr(&listen_hp.to_string()).await?;
        abx::tunnel::run_hub(
            addr,
            node_id,
            hub_uid,
            token,
            hub_key_hash,
            advertise,
            allowed_ports,
            nodes_path,
            token_path,
            cookie_home,
        )
        .await
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => report_error(false, &err),
    }
}

fn refresh_hub_cookie_after_rotation(loaded: &LoadedConfig) {
    let _ = loaded;
    println!(
        "已轮换网络 token；其他已批准节点会在重连后自动重新获取 token，原生 cookie 同步会直接使用新 token 加解密（无需刷新额外服务）"
    );
}

fn cmd_hub_action(loaded: &LoadedConfig, action: HubAction) -> ExitCode {
    use abx::tunnel::enroll::{self, EnrollmentStatus};

    let path = loaded.paths.hub_nodes_path();
    match action {
        HubAction::Rename { new_id } => cmd_hub_rename(loaded, &new_id),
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
                        "  {}  地址={}  监听端口={}  申请时间={}  说明={}",
                        record.node_id,
                        record.last_addr.as_deref().unwrap_or("-"),
                        record.listen_port,
                        record.created_at,
                        if record.description.trim().is_empty() {
                            "-"
                        } else {
                            record.description.as_str()
                        }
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
                        "  {}  {}  地址={}  监听端口={}  说明={}",
                        record.node_id,
                        record.status.as_str(),
                        record.last_addr.as_deref().unwrap_or("-"),
                        record.listen_port,
                        if record.description.trim().is_empty() {
                            "-"
                        } else {
                            record.description.as_str()
                        }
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
                    Ok(true) => refresh_hub_cookie_after_rotation(loaded),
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

#[allow(clippy::too_many_lines)]
fn cmd_node(id: Option<String>, listen: Option<String>, advertise: Option<String>) -> ExitCode {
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
    let node_key = loaded.config.node.node_key.clone().unwrap_or_default();
    if node_key.trim().is_empty() {
        eprintln!(
            "abx node: 缺少节点身份密钥，请执行 `abx init`（默认 node 角色）自动生成 node_key"
        );
        return ExitCode::from(2);
    }
    let advertise =
        advertise.or_else(|| loaded.config.node.advertise.clone()).filter(|v| !v.trim().is_empty());
    let listen_hp = match parse_host_port(&listen_text) {
        Ok(hp) => hp,
        Err(err) => {
            eprintln!("abx node: 无效的 --listen 地址 `{listen_text}`：{err}");
            return ExitCode::from(2);
        }
    };
    let Some(node_uid) = loaded.config.node.resolved_uid() else {
        eprintln!("abx node: 无法确定本节点稳定 uid，请执行 `abx init`");
        return ExitCode::from(2);
    };
    let hub_specs: Vec<HubRuntimeSpec> = loaded
        .config
        .node
        .hubs
        .iter()
        .map(|hub| {
            (
                hub.canonical_id().to_string(),
                hub.display_name().to_string(),
                hub.key_salt().to_string(),
                hub.address.clone(),
                hub.network_token.clone(),
            )
        })
        .collect();
    let runtime = match runtime_or_exit("abx node") {
        Ok(runtime) => runtime,
        Err(code) => return code,
    };
    let allowed_ports = loaded.config.allowed_target_ports();
    let config_path = Some(loaded.paths.config_path.clone());
    let cookie_home = abx::config::home_dir().ok();
    let result = runtime.block_on(async move {
        let addr = abx::tunnel::resolve_socket_addr(&listen_hp.to_string()).await?;
        let mut runtime_hubs = Vec::with_capacity(hub_specs.len());
        for (uid, name, key_salt, address, token) in hub_specs {
            let hub_addr = abx::tunnel::resolve_socket_addr(&address)
                .await
                .map_err(|err| anyhow::anyhow!("解析 hub `{name}` 地址 `{address}` 失败: {err}"))?;
            runtime_hubs.push(abx::tunnel::NodeHubRuntime {
                uid,
                name,
                key_salt,
                address: hub_addr,
                token,
            });
        }
        abx::tunnel::run_node(
            addr,
            node_id,
            node_uid,
            node_key,
            advertise,
            runtime_hubs,
            allowed_ports,
            config_path,
            cookie_home,
        )
        .await
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => report_error(false, &err),
    }
}

fn parse_on_off(raw: &str, what: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Ok(true),
        "off" | "false" | "no" | "0" => Ok(false),
        other => Err(format!("无效的 {what} 取值 `{other}`（可选：on、off）")),
    }
}

type HubRuntimeSpec = (String, String, String, String, String);

fn unique_peer_name(node: &abx_core::config::NodeConfig, base: &str) -> String {
    if node.peer_by_name(base).is_none() {
        return base.to_string();
    }
    let mut counter = 2usize;
    loop {
        let candidate = format!("{base}-{counter}");
        if node.peer_by_name(&candidate).is_none() {
            return candidate;
        }
        counter += 1;
    }
}

/// 规范化 `abx node hub add` 的地址：省略端口时补默认 hub 端口 7940。
fn parse_node_selector(raw: &str) -> Result<String, String> {
    let value = raw.trim();
    if value.is_empty() {
        Err("source 节点选择器不能为空".to_string())
    } else {
        Ok(value.to_string())
    }
}

fn normalize_hub_address(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AddrError::Empty.to_string());
    }
    let parsed = match parse_host_port(trimmed) {
        Ok(hp) => hp,
        Err(AddrError::MissingPort(_))
            if !trimmed.contains(':') || (trimmed.starts_with('[') && trimmed.ends_with(']')) =>
        {
            let with_port = format!("{trimmed}:{}", abx_core::config::DEFAULT_HUB_PORT);
            parse_host_port(&with_port).map_err(|err| err.to_string())?
        }
        Err(err) => return Err(err.to_string()),
    };
    if parsed.port == 0 {
        return Err("端口不能为 0".to_string());
    }
    Ok(parsed.to_string())
}

/// 首次启用 cookie 出站目标前，在 macOS 交互终端自动触发一次钥匙串授权。
///
/// 非交互终端不尝试弹密码提示，也不修改配置；已有 `ok`/普通导出错误状态时保持原有行为。
fn ensure_source_keychain_for_send_targets(
    loaded: &LoadedConfig,
    sys: &dyn abx::system::System,
    node_after: &abx_core::config::NodeConfig,
    action: &str,
) -> Result<(), ExitCode> {
    if !sys.is_macos() {
        return Ok(());
    }
    let state = abx::cookie_sync::read_cookie_source_state(&loaded.paths.cache_dir);
    if !abx::cookie_sync::cookie_source_needs_setup(node_after, state.as_ref()) {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        eprintln!(
            "{action}: 首次开启 Cookie 推送需要在 macOS 交互终端完成一次钥匙串授权；当前不是交互终端，未修改 peer 配置。\n请先在 Mac 终端运行 `abx cookie setup-keychain`，完成后重新执行本命令。"
        );
        return Err(ExitCode::from(2));
    }
    println!(
        "{action}: 首次开启 Cookie 推送，需要先完成一次 macOS 钥匙串授权（登录密码仅用于本次授权，不会保存）。"
    );
    let code = abx::cookie_sync::setup_keychain_exit_code(&loaded.paths);
    if code != 0 {
        eprintln!("{action}: 钥匙串授权未完成，未修改 peer 配置。");
        return Err(ExitCode::from(code));
    }
    Ok(())
}

fn restart_service_after_config_change(
    sys: &dyn abx::system::System,
    home: &std::path::Path,
    is_hub: bool,
) {
    let uid = sys.uid().unwrap_or(501);
    if sys.is_macos() {
        let (label, file, label_name) = if is_hub {
            (
                abx::templates::LAUNCH_AGENT_HUB_LABEL,
                abx::templates::LAUNCH_AGENT_HUB_FILE,
                "abx-hub",
            )
        } else {
            (
                abx::templates::LAUNCH_AGENT_NODE_LABEL,
                abx::templates::LAUNCH_AGENT_NODE_FILE,
                "abx-node",
            )
        };
        let plist = home.join("Library/LaunchAgents").join(file);
        if !sys.exists(&plist) {
            println!(
                "提示: 尚未安装 {label_name} 服务；运行 `abx {}` 或先执行 `abx init`",
                if is_hub { "hub" } else { "node" }
            );
            return;
        }
        let target = format!("gui/{uid}/{label}");
        match sys.run("launchctl", &["kickstart", "-k", &target]) {
            Ok(out) if out.success => println!("已重启 {label_name} 服务以应用新配置"),
            Ok(out) => eprintln!(
                "警告: 重启 {label_name} 失败（{}）；请手工执行: launchctl kickstart -k {target}",
                out.stderr.trim()
            ),
            Err(err) => eprintln!("警告: 无法执行 launchctl（{err:#}）"),
        }
    } else {
        let (unit, label_name) = if is_hub {
            (abx::templates::UNIT_ABX_HUB, "abx-hub.service")
        } else {
            (abx::templates::UNIT_ABX_NODE, "abx-node.service")
        };
        let path = home.join(".config/systemd/user").join(unit);
        if !sys.exists(&path) {
            println!(
                "提示: 尚未安装 {label_name}；运行 `abx {}` 或先执行 `abx init`",
                if is_hub { "hub" } else { "node" }
            );
            return;
        }
        match sys.run("systemctl", &["--user", "restart", unit]) {
            Ok(out) if out.success => println!("已重启 {label_name} 以应用新配置"),
            Ok(out) => eprintln!(
                "警告: 重启 {label_name} 失败（{}）；请手工执行: systemctl --user restart {unit}",
                out.stderr.trim()
            ),
            Err(err) => eprintln!("警告: 无法执行 systemctl（{err:#}）"),
        }
    }
}

fn restart_node_service_after_config_change(sys: &dyn abx::system::System, home: &std::path::Path) {
    restart_service_after_config_change(sys, home, false);
}

fn cmd_hub_rename(loaded: &LoadedConfig, new_id: &str) -> ExitCode {
    let new_id = new_id.trim();
    if let Err(err) = abx::tunnel::enroll::validate_node_id(new_id) {
        eprintln!("abx hub rename: {err}");
        return ExitCode::from(2);
    }
    if let Err(err) = abx::config::ensure_hub_startup(&loaded.paths.config_path) {
        return report_error(false, &err);
    }
    let path = loaded.paths.hub_nodes_path();
    if let Ok(registry) = abx::tunnel::enroll::load(&path)
        && let Some(member) = registry.nodes.iter().find(|r| r.node_id == new_id)
    {
        eprintln!(
            "abx hub rename: 显示名 `{new_id}` 已被成员节点占用（uid {}），请换一个名称",
            member.node_uid
        );
        return ExitCode::from(2);
    }
    if let Some(old) = loaded.config.node.id.as_deref().filter(|v| v.trim() == new_id) {
        println!(
            "hub 显示名已经是 `{old}`（uid {} 不变）",
            loaded.config.node.resolved_uid().unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }
    if let Err(err) = abx::config::update_node_config(&loaded.paths.config_path, |node| {
        node.id = Some(new_id.to_string());
        Ok(())
    }) {
        return report_error(false, &err);
    }
    let uid = abx::config::load()
        .ok()
        .and_then(|cfg| cfg.config.node.resolved_uid())
        .unwrap_or_else(|| "-".to_string());
    println!("已将 hub 显示名改为 `{new_id}`（稳定 uid {uid} 不变；密钥、审批与连接无需重做）");
    restart_service_after_config_change(&abx::system::RealSystem, &loaded.paths.home, true);
    ExitCode::SUCCESS
}

fn cmd_node_rename(new_id: &str) -> ExitCode {
    let loaded = match abx::config::load_for_node_client() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let new_id = new_id.trim();
    if let Err(err) = abx::tunnel::enroll::validate_node_id(new_id) {
        eprintln!("abx node rename: {err}");
        return ExitCode::from(2);
    }
    if new_id == "hub" {
        eprintln!("abx node rename: `hub` 为 hub 保留名，请换一个节点显示名");
        return ExitCode::from(2);
    }
    if let Some(old) = loaded.config.node.id.as_deref().filter(|v| v.trim() == new_id) {
        println!(
            "节点显示名已经是 `{old}`（uid {} 不变）",
            loaded.config.node.resolved_uid().unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }
    if let Err(err) = abx::config::update_node_config(&loaded.paths.config_path, |node| {
        node.id = Some(new_id.to_string());
        Ok(())
    }) {
        return report_error(false, &err);
    }
    let uid = abx::config::load()
        .ok()
        .and_then(|cfg| cfg.config.node.resolved_uid())
        .unwrap_or_else(|| "-".to_string());
    println!(
        "已将节点显示名改为 `{new_id}`（稳定 uid {uid} 不变；密钥、审批与已绑定 peer 无需重做）"
    );
    println!(
        "hub 管理员可用 `abx hub nodes` 查看新名称；若该节点在旧注册表中尚未绑定 uid，重启节点联网时会自动迁移"
    );
    let sys = abx::system::RealSystem;
    if let Err(err) = abx::init::refresh_cookie_configuration(&loaded, &sys, false) {
        eprintln!("警告: 更新 cookie 配置失败: {err:#}");
    }
    restart_node_service_after_config_change(&sys, &loaded.paths.home);
    ExitCode::SUCCESS
}

fn cmd_node_describe(text: Option<&str>, clear: bool) -> ExitCode {
    let loaded = match abx::config::load_for_node_client() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let current = loaded.config.node.description.trim().to_string();
    if text.is_none() && !clear {
        if current.is_empty() {
            println!("节点说明未设置（可用 `abx node describe <TEXT>` 设置）");
        } else {
            println!("{current}");
        }
        return ExitCode::SUCCESS;
    }
    let value = if clear {
        String::new()
    } else {
        match abx_core::config::validate_node_description(text.unwrap_or_default()) {
            Ok(value) => value,
            Err(err) => {
                eprintln!("abx node describe: {err}");
                return ExitCode::from(2);
            }
        }
    };
    if value == current {
        println!("节点说明未变化");
        return ExitCode::SUCCESS;
    }
    if let Err(err) = abx::config::update_node_config(&loaded.paths.config_path, |node| {
        node.description.clone_from(&value);
        Ok(())
    }) {
        return report_error(false, &err);
    }
    if value.is_empty() {
        println!("已清空节点说明");
    } else {
        println!("已设置节点说明: {value}");
    }
    println!("说明会随节点注册同步到 hub；agent 可通过 `abw nodes` / `abx hub nodes` 查看");
    let sys = abx::system::RealSystem;
    let is_hub = loaded.config.node.role == Some(abx_core::config::NodeRole::Hub);
    restart_service_after_config_change(&sys, &loaded.paths.home, is_hub);
    ExitCode::SUCCESS
}

fn apply_hub_config_change(
    _loaded: &LoadedConfig,
    sys: &dyn abx::system::System,
) -> Result<(), Error> {
    let reloaded = abx::config::load()?;
    let summary = abx::init::refresh_cookie_configuration(&reloaded, sys, false)?;
    for action in &summary.actions {
        println!("{action}");
    }
    for warning in &summary.warnings {
        eprintln!("警告: {warning}");
    }
    restart_node_service_after_config_change(sys, &reloaded.paths.home);
    Ok(())
}

fn select_hub<'a>(
    node: &'a abx_core::config::NodeConfig,
    selector: &str,
    scope: &str,
) -> Result<&'a abx_core::config::NodeHub, String> {
    let selector = selector.trim();
    if selector.is_empty() {
        return Err("hub 选择器不能为空".to_string());
    }
    let matches: Vec<&abx_core::config::NodeHub> = node
        .hubs
        .iter()
        .filter(|hub| {
            hub.canonical_id() == selector
                || hub.name.trim() == selector
                || hub.address.trim() == selector
        })
        .collect();
    match matches.as_slice() {
        [] => Err(format!(
            "{scope}: 未找到 hub `{selector}`（运行 `abx node hub list` 查看 uid/名称/地址）"
        )),
        [only] => Ok(only),
        many => {
            let list: Vec<String> =
                many.iter().map(|hub| format!("{} ({})", hub.name, hub.canonical_id())).collect();
            Err(format!(
                "{scope}: hub 选择器 `{selector}` 匹配到多个 hub：{}，请改用 uid 或地址",
                list.join(", ")
            ))
        }
    }
}

fn peer_base_from_hub_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '-' })
        .collect();
    let trimmed = cleaned.trim_matches(['-', '_']);
    if trimmed.is_empty() { "hub".to_string() } else { trimmed.chars().take(48).collect() }
}

/// 解析 `<hub>/<node>` 或单 hub 下的 `<node>`，并绑定到 hub 稳定 uid 与目标节点稳定 uid。
fn resolve_peer_target(
    node: &abx_core::config::NodeConfig,
    raw: &str,
) -> Result<(String, String, String), String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("对端不能为空".to_string());
    }
    let (hub, target) = if let Some((hub_selector, node_selector)) = raw.split_once('/') {
        let hub_selector = hub_selector.trim();
        let node_selector = node_selector.trim();
        if hub_selector.is_empty() || node_selector.is_empty() {
            return Err("目标格式应为 `<hub>/<node_id>`".to_string());
        }
        (select_hub(node, hub_selector, "abx node peer add")?, node_selector)
    } else {
        match node.hubs.as_slice() {
            [] => {
                return Err("尚未配置 hub，请先执行 `abx node hub add <host[:port]>`".to_string());
            }
            [only] => (only, raw),
            _ => {
                return Err("配置了多个 hub，请用 `<hub>/<node_id>` 指定对端节点".to_string());
            }
        }
    };
    let hub_key = hub.canonical_id().to_string();
    if hub_key.is_empty() {
        return Err("hub 缺少 uid/名称配置，请重新执行 `abx node hub add`".to_string());
    }
    if target == "hub" {
        let target_uid =
            if hub.uid.trim().is_empty() { hub_key.clone() } else { hub.uid.trim().to_string() };
        return Ok((hub_key, "hub".to_string(), target_uid));
    }
    abx::tunnel::enroll::validate_node_id(target).map_err(|err| err.to_string())?;
    if hub.network_token.trim().is_empty() {
        return Err(format!(
            "hub `{}` 尚未获得 token，无法查询节点 `{target}` 的稳定 uid；请先完成入网审批并让节点上线后重试",
            hub.display_name()
        ));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("初始化网络运行时失败: {err}"))?;
    let address = hub.address.clone();
    let token = hub.network_token.trim().to_string();
    let target_selector = target.to_string();
    let (node_uid, node_display) = runtime
        .block_on(async move {
            let hub_addr = abx::tunnel::resolve_socket_addr(&address).await?;
            abx::tunnel::resolve_node_identity(hub_addr, &token, &target_selector).await
        })
        .map_err(|err| format!("查询节点 `{target}` 身份失败: {err:#}"))?;
    Ok((hub_key, node_display, node_uid))
}

fn parse_peer_flag(value: Option<String>, what: &str) -> Result<Option<bool>, String> {
    value.map(|raw| parse_on_off(&raw, what)).transpose()
}

#[allow(clippy::too_many_lines)]
fn cmd_node_hub(action: NodeHubAction) -> ExitCode {
    // 与 abx connect / abw 对齐：客户端命令加载时先完成旧 hub 配置迁移，保证角色判定一致。
    let loaded = match abx::config::load_for_node_client() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let sys = abx::system::RealSystem;
    match action {
        NodeHubAction::List { json } => {
            let is_hub = loaded.config.node.role == Some(abx_core::config::NodeRole::Hub);
            let uplinks = if is_hub {
                match abx::node_client::resolve_uplinks(&loaded.config.node) {
                    Ok(uplinks) => Some(uplinks),
                    Err(err) => {
                        eprintln!("abx node hub list: {err}");
                        return ExitCode::from(2);
                    }
                }
            } else {
                None
            };
            if json {
                let hubs: Vec<serde_json::Value> = match &uplinks {
                    Some(uplinks) => uplinks
                        .iter()
                        .map(|uplink| {
                            serde_json::json!({
                                "uid": uplink.uid,
                                "name": uplink.name,
                                "address": uplink.address,
                                "hasToken": !uplink.token.trim().is_empty(),
                                "self": true,
                            })
                        })
                        .collect(),
                    None => loaded
                        .config
                        .node
                        .hubs
                        .iter()
                        .map(|hub| {
                            serde_json::json!({
                                "uid": hub.uid,
                                "name": hub.name,
                                "address": hub.address,
                                "hasToken": !hub.network_token.trim().is_empty(),
                            })
                        })
                        .collect(),
                };
                let envelope = serde_json::json!({
                    "ok": true,
                    "data": {
                        "role": loaded.config.node.role.map(abx_core::config::NodeRole::as_str),
                        "id": loaded.config.node.id,
                        "uid": loaded.config.node.resolved_uid(),
                        "hubs": hubs,
                    }
                });
                println!("{envelope}");
            } else if let Some(uplinks) = &uplinks {
                println!(
                    "本机角色为 hub：客户端使用自身 self-uplink（source_node 为本机 uid，无需添加上游 hub）"
                );
                println!("NAME             UID               ADDRESS                  TOKEN");
                for uplink in uplinks {
                    println!(
                        "{:<16} {:<17} {:<24} {}",
                        uplink.name,
                        uplink.uid,
                        uplink.address,
                        if uplink.token.trim().is_empty() { "未配置" } else { "已配置" },
                    );
                }
            } else if loaded.config.node.hubs.is_empty() {
                println!("尚未配置 hub。执行 `abx node hub add <host[:port]>` 添加。");
            } else {
                println!("NAME             UID               ADDRESS                  TOKEN");
                for hub in &loaded.config.node.hubs {
                    println!(
                        "{:<16} {:<17} {:<24} {}",
                        hub.display_name(),
                        hub.canonical_id(),
                        hub.address,
                        if hub.network_token.trim().is_empty() { "待审批" } else { "已获取" },
                    );
                }
            }
            ExitCode::SUCCESS
        }
        NodeHubAction::Add { address } => {
            if loaded.config.node.role == Some(abx_core::config::NodeRole::Hub) {
                eprintln!(
                    "abx node hub add: 本机角色为 hub，客户端使用自身 self-uplink，无需添加其他 hub"
                );
                return ExitCode::from(2);
            }
            let address = match normalize_hub_address(&address) {
                Ok(address) => address,
                Err(err) => {
                    eprintln!("abx node hub add: 无效的 hub 地址 `{}`：{err}", address.trim());
                    return ExitCode::from(2);
                }
            };
            if let Some(existing) = loaded.config.node.hubs.iter().find(|hub| {
                normalize_hub_address(&hub.address).ok().as_deref() == Some(address.as_str())
                    || hub.address.trim() == address
            }) {
                eprintln!(
                    "abx node hub add: 地址 `{address}` 已被 hub `{}`（{}）使用（省略端口默认为 {}）",
                    existing.display_name(),
                    existing.canonical_id(),
                    abx_core::config::DEFAULT_HUB_PORT
                );
                return ExitCode::from(2);
            }
            let runtime = match runtime_or_exit("abx node hub add") {
                Ok(runtime) => runtime,
                Err(code) => return code,
            };
            let addr_text = address.clone();
            let discovered = runtime.block_on(async move {
                let hub_addr = abx::tunnel::resolve_socket_addr(&addr_text)
                    .await
                    .map_err(|err| anyhow::anyhow!("{err}"))?;
                abx::tunnel::discover_hub(hub_addr).await
            });
            let (hub_name, hub_uid) = match discovered {
                Ok(value) => value,
                Err(err) => {
                    eprintln!(
                        "abx node hub add: 无法从 `{address}` 读取 hub 身份（需要 hub 在线且两端版本匹配）: {err:#}"
                    );
                    return ExitCode::from(2);
                }
            };
            if let Some(existing) = loaded
                .config
                .node
                .hubs
                .iter()
                .find(|hub| hub.canonical_id() == hub_uid || hub.uid.trim() == hub_uid)
            {
                eprintln!(
                    "abx node hub add: 该 hub（uid {hub_uid}）已在配置中（{} @ {}），无需重复添加",
                    existing.display_name(),
                    existing.address
                );
                return ExitCode::from(2);
            }
            if loaded.config.node.hubs.iter().any(|hub| hub.display_name() == hub_name) {
                eprintln!(
                    "提示: 已连接的其他 hub 也使用显示名 `{hub_name}`；多 hub 路由请用 `{hub_name}` 可能歧义，可用 uid `{hub_uid}` 或地址 `{address}` 指定"
                );
            }
            let peer_name =
                unique_peer_name(&loaded.config.node, &peer_base_from_hub_name(&hub_name));
            let hub = abx_core::config::NodeHub {
                uid: hub_uid.clone(),
                name: hub_name.clone(),
                key_salt: String::new(),
                address: address.clone(),
                network_token: String::new(),
            };
            let peer = abx_core::config::NodePeer {
                name: peer_name.clone(),
                hub: hub_uid.clone(),
                node_id: "hub".to_string(),
                node_uid: hub_uid.clone(),
                ..abx_core::config::NodePeer::default()
            };
            let config_path = loaded.paths.config_path.clone();
            let apply = abx::config::update_node_config(&config_path, |node| {
                node.hubs.push(hub.clone());
                node.peers.push(peer.clone());
                Ok(())
            });
            if let Err(err) = apply {
                return report_error(false, &err);
            }
            println!(
                "已添加 hub `{hub_name}`（uid {hub_uid}） → {address}；已创建指向该 hub 的 peer `{peer_name}`（send_cookie=off，allow_chrome=off）"
            );
            println!(
                "如需向该 hub 同步 cookie，请在 source 上执行 `abx node peer set {peer_name} --send-cookie on`"
            );
            if let Err(err) = apply_hub_config_change(&loaded, &sys) {
                eprintln!("警告: 更新 cookie/节点服务失败: {err:#}");
            }
            println!(
                "节点将自动向该 hub 申请加入；请在 hub 上执行 `abx hub approve {}`（可在 `abx status` 查看 token 状态）",
                loaded.config.node.id.as_deref().unwrap_or("<node-id>")
            );
            ExitCode::SUCCESS
        }
        NodeHubAction::Remove { name } => {
            if loaded.config.node.role == Some(abx_core::config::NodeRole::Hub) {
                eprintln!(
                    "abx node hub remove: 本机角色为 hub，客户端使用自身 self-uplink，无需移除上游 hub"
                );
                return ExitCode::from(2);
            }
            let hub = match select_hub(&loaded.config.node, &name, "abx node hub remove") {
                Ok(hub) => hub.clone(),
                Err(err) => {
                    eprintln!("{err}");
                    return ExitCode::from(2);
                }
            };
            let hub_key = hub.canonical_id().to_string();
            let hub_display = hub.display_name().to_string();
            let legacy_name =
                if hub.uid.trim().is_empty() { hub.name.clone() } else { String::new() };
            let removed_peers = loaded
                .config
                .node
                .peers
                .iter()
                .filter(|peer| {
                    peer.hub == hub_key || (!legacy_name.is_empty() && peer.hub == legacy_name)
                })
                .count();
            let config_path = loaded.paths.config_path.clone();
            if let Err(err) = abx::config::update_node_config(&config_path, |node| {
                node.hubs.retain(|item| item.canonical_id() != hub_key);
                node.peers.retain(|peer| {
                    peer.hub != hub_key && (legacy_name.is_empty() || peer.hub != legacy_name)
                });
                Ok(())
            }) {
                return report_error(false, &err);
            }
            println!(
                "已移除 hub `{hub_display}`（{hub_key}），同时移除 {removed_peers} 个经由它的 peer 条目"
            );
            if let Err(err) = apply_hub_config_change(&loaded, &sys) {
                eprintln!("警告: 更新 cookie/节点服务失败: {err:#}");
            }
            ExitCode::SUCCESS
        }
    }
}

#[allow(clippy::too_many_lines)]
fn cmd_node_peer(action: NodePeerAction) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let sys = abx::system::RealSystem;
    match action {
        NodePeerAction::List { json } => {
            if json {
                let envelope = serde_json::json!({
                    "ok": true,
                    "data": {
                        "id": loaded.config.node.id,
                        "role": loaded.config.node.cookie_sync.as_str(),
                        "chromeAccess": loaded.config.node.chrome_access.as_str(),
                        "peers": loaded.config.node.peers.iter().map(|peer| {
                            serde_json::json!({
                                "name": peer.name,
                                "hub": peer.hub,
                                "nodeId": peer.node_id,
                                "nodeUid": peer.node_uid,
                                "enabled": peer.enabled,
                                "sendCookie": peer.send_cookie,
                                "allowChrome": peer.allow_chrome,
                            })
                        }).collect::<Vec<_>>(),
                    }
                });
                println!("{envelope}");
            } else {
                println!("chrome_access = {}", loaded.config.node.chrome_access.as_str());
                if loaded.config.node.peers.is_empty() {
                    println!(
                        "尚未配置 peer。执行 `abx node peer add <name> <hub>/<node_id> [--send-cookie on] [--allow-chrome on]` 添加。"
                    );
                } else {
                    println!(
                        "NAME             HUB            NODE               ENABLED  SEND_COOKIE  ALLOW_CHROME"
                    );
                    for peer in &loaded.config.node.peers {
                        println!(
                            "{:<16} {:<14} {:<18} {:<8} {:<12} {}",
                            peer.name,
                            if peer.hub.is_empty() { "-" } else { &peer.hub },
                            peer.node_id,
                            if peer.enabled { "on" } else { "off" },
                            if peer.send_cookie { "on" } else { "off" },
                            if peer.allow_chrome { "on" } else { "off" },
                        );
                    }
                    if loaded.config.node.cookie_sync != abx_core::config::CookieSyncMode::Source
                        && loaded.config.node.peers.iter().any(|peer| peer.send_cookie)
                    {
                        println!(
                            "提示: 当前 cookie_sync={}；send_cookie 仅在 source 角色下生效",
                            loaded.config.node.cookie_sync.as_str()
                        );
                    }
                    if loaded.config.node.chrome_access == abx_core::config::ChromeAccessMode::All
                        && loaded.config.node.peers.iter().any(|peer| peer.allow_chrome)
                    {
                        println!(
                            "提示: 当前 chrome_access=all，所有已批准节点都可访问本机 Chrome；切到 allowlist 后 allow_chrome 才会限制来源"
                        );
                    }
                }
            }
            ExitCode::SUCCESS
        }
        NodePeerAction::Add { name, target, send_cookie, allow_chrome } => {
            let name = name.trim().to_string();
            if let Err(err) = abx::templates::validate_peer_name(&name) {
                eprintln!("abx node peer add: {err}");
                return ExitCode::from(2);
            }
            if loaded.config.node.peer_by_name(&name).is_some() {
                eprintln!("abx node peer add: 已存在同名 peer `{name}`");
                return ExitCode::from(2);
            }
            let (hub_key, node_id, node_uid) =
                match resolve_peer_target(&loaded.config.node, &target) {
                    Ok(value) => value,
                    Err(err) => {
                        eprintln!("abx node peer add: {err}");
                        return ExitCode::from(2);
                    }
                };
            if let Some(existing) = loaded.config.node.peer_by_target(&hub_key, &node_uid) {
                eprintln!(
                    "abx node peer add: 已存在指向 `{}@{}` 的 peer `{}`",
                    hub_key, node_id, existing.name
                );
                return ExitCode::from(2);
            }
            let send_cookie = match parse_peer_flag(send_cookie, "send-cookie") {
                Ok(value) => value.unwrap_or(false),
                Err(err) => {
                    eprintln!("abx node peer add: {err}");
                    return ExitCode::from(2);
                }
            };
            let allow_chrome = match parse_peer_flag(allow_chrome, "allow-chrome") {
                Ok(value) => value.unwrap_or(false),
                Err(err) => {
                    eprintln!("abx node peer add: {err}");
                    return ExitCode::from(2);
                }
            };
            let peer = abx_core::config::NodePeer {
                name: name.clone(),
                hub: hub_key.clone(),
                node_id: node_id.clone(),
                node_uid: node_uid.clone(),
                enabled: true,
                send_cookie,
                allow_chrome,
            };
            let mut node_after = loaded.config.node.clone();
            node_after.peers.push(peer.clone());
            if let Err(code) = ensure_source_keychain_for_send_targets(
                &loaded,
                &sys,
                &node_after,
                "abx node peer add",
            ) {
                return code;
            }
            let config_path = loaded.paths.config_path.clone();
            let peer_for_update = peer.clone();
            if let Err(err) = abx::config::update_node_config(&config_path, |node| {
                node.peers.push(peer_for_update.clone());
                Ok(())
            }) {
                return report_error(false, &err);
            }
            println!(
                "已添加 peer `{name}` → {node_id}（uid {node_uid}）@{}：send_cookie={} allow_chrome={}",
                if hub_key.is_empty() { "-" } else { &hub_key },
                if send_cookie { "on" } else { "off" },
                if allow_chrome { "on" } else { "off" },
            );
            if allow_chrome
                && loaded.config.node.chrome_access == abx_core::config::ChromeAccessMode::All
            {
                println!(
                    "提示: 当前 chrome_access=all；如需仅允许 allow_chrome 的对端访问本机 Chrome，请执行 `abx node chrome-access allowlist`"
                );
            }
            if send_cookie
                && loaded.config.node.cookie_sync != abx_core::config::CookieSyncMode::Source
            {
                println!(
                    "提示: 当前 cookie_sync={}；send_cookie 配置已保存，切换到 source 后生效",
                    loaded.config.node.cookie_sync.as_str()
                );
            }
            if let Err(err) = apply_hub_config_change(&loaded, &sys) {
                eprintln!("警告: 更新 cookie/节点服务失败: {err:#}");
            }
            ExitCode::SUCCESS
        }
        NodePeerAction::Remove { name } => {
            let name = name.trim().to_string();
            if loaded.config.node.peer_by_name(&name).is_none() {
                eprintln!("abx node peer remove: 不存在 peer `{name}`");
                return ExitCode::from(2);
            }
            let config_path = loaded.paths.config_path.clone();
            if let Err(err) = abx::config::update_node_config(&config_path, |node| {
                node.peers.retain(|peer| peer.name != name);
                Ok(())
            }) {
                return report_error(false, &err);
            }
            println!("已移除 peer `{name}`");
            if let Err(err) = apply_hub_config_change(&loaded, &sys) {
                eprintln!("警告: 更新 cookie/节点服务失败: {err:#}");
            }
            ExitCode::SUCCESS
        }
        NodePeerAction::On { name } => set_peer_enabled(&name, true),
        NodePeerAction::Off { name } => set_peer_enabled(&name, false),
        NodePeerAction::Set { name, send_cookie, allow_chrome } => {
            let name = name.trim().to_string();
            if loaded.config.node.peer_by_name(&name).is_none() {
                eprintln!("abx node peer set: 不存在 peer `{name}`");
                return ExitCode::from(2);
            }
            if send_cookie.is_none() && allow_chrome.is_none() {
                eprintln!(
                    "abx node peer set: 至少指定一个 --send-cookie on|off 或 --allow-chrome on|off"
                );
                return ExitCode::from(2);
            }
            let send_cookie = match parse_peer_flag(send_cookie, "send-cookie") {
                Ok(value) => value,
                Err(err) => {
                    eprintln!("abx node peer set: {err}");
                    return ExitCode::from(2);
                }
            };
            let allow_chrome = match parse_peer_flag(allow_chrome, "allow-chrome") {
                Ok(value) => value,
                Err(err) => {
                    eprintln!("abx node peer set: {err}");
                    return ExitCode::from(2);
                }
            };
            let mut node_after = loaded.config.node.clone();
            if let Some(peer) = node_after.peers.iter_mut().find(|peer| peer.name == name) {
                if let Some(value) = send_cookie {
                    peer.send_cookie = value;
                }
                if let Some(value) = allow_chrome {
                    peer.allow_chrome = value;
                }
            }
            if let Err(code) = ensure_source_keychain_for_send_targets(
                &loaded,
                &sys,
                &node_after,
                "abx node peer set",
            ) {
                return code;
            }
            let config_path = loaded.paths.config_path.clone();
            let peer_name = name.clone();
            if let Err(err) = abx::config::update_node_config(&config_path, |node| {
                if let Some(peer) = node.peers.iter_mut().find(|peer| peer.name == peer_name) {
                    if let Some(value) = send_cookie {
                        peer.send_cookie = value;
                    }
                    if let Some(value) = allow_chrome {
                        peer.allow_chrome = value;
                    }
                }
                Ok(())
            }) {
                return report_error(false, &err);
            }
            let peer = loaded.config.node.peer_by_name(&name).cloned().unwrap_or_default();
            println!(
                "已更新 peer `{name}`：send_cookie={} allow_chrome={}",
                if send_cookie.unwrap_or(peer.send_cookie) { "on" } else { "off" },
                if allow_chrome.unwrap_or(peer.allow_chrome) { "on" } else { "off" },
            );
            if allow_chrome == Some(true)
                && loaded.config.node.chrome_access == abx_core::config::ChromeAccessMode::All
            {
                println!(
                    "提示: 当前 chrome_access=all；如需仅允许 allow_chrome 的对端访问本机 Chrome，请执行 `abx node chrome-access allowlist`"
                );
            }
            if let Err(err) = apply_hub_config_change(&loaded, &sys) {
                eprintln!("警告: 更新 cookie/节点服务失败: {err:#}");
            }
            ExitCode::SUCCESS
        }
    }
}

fn set_peer_enabled(name: &str, enabled: bool) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let sys = abx::system::RealSystem;
    let name = name.trim().to_string();
    if loaded.config.node.peer_by_name(&name).is_none() {
        eprintln!("abx node peer: 不存在 peer `{name}`");
        return ExitCode::from(2);
    }
    if enabled {
        let mut node_after = loaded.config.node.clone();
        if let Some(peer) = node_after.peers.iter_mut().find(|peer| peer.name == name) {
            peer.enabled = true;
        }
        if let Err(code) =
            ensure_source_keychain_for_send_targets(&loaded, &sys, &node_after, "abx node peer on")
        {
            return code;
        }
    }
    let config_path = loaded.paths.config_path.clone();
    let peer_name = name.clone();
    if let Err(err) = abx::config::update_node_config(&config_path, |node| {
        if let Some(peer) = node.peers.iter_mut().find(|peer| peer.name == peer_name) {
            peer.enabled = enabled;
        }
        Ok(())
    }) {
        return report_error(false, &err);
    }
    println!("已将 peer `{name}` 设为 {}", if enabled { "on" } else { "off" });
    if let Err(err) = apply_hub_config_change(&loaded, &sys) {
        eprintln!("警告: 更新 cookie/节点服务失败: {err:#}");
    }
    ExitCode::SUCCESS
}

fn cmd_node_chrome_access(mode: Option<&str>) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let current = loaded.config.node.chrome_access;
    let Some(raw) = mode else {
        match current {
            abx_core::config::ChromeAccessMode::All => {
                println!("chrome_access = all（所有已批准节点均可访问本机 Chrome / 远程端口）");
            }
            abx_core::config::ChromeAccessMode::Allowlist => {
                println!(
                    "chrome_access = allowlist（仅 [[node.peers]] 中 enabled 且 allow_chrome = true 的对端可访问）"
                );
            }
        }
        return ExitCode::SUCCESS;
    };
    let new_mode = match abx_core::config::ChromeAccessMode::parse(raw) {
        Ok(mode) => mode,
        Err(err) => {
            eprintln!("abx node chrome-access: {err}");
            return ExitCode::from(2);
        }
    };
    let config_path = loaded.paths.config_path.clone();
    if let Err(err) = abx::config::update_node_config(&config_path, |node| {
        node.chrome_access = new_mode;
        Ok(())
    }) {
        return report_error(false, &err);
    }
    println!("已设置 chrome_access = {}", new_mode.as_str());
    if new_mode == abx_core::config::ChromeAccessMode::Allowlist {
        let allowed = loaded
            .config
            .node
            .peers
            .iter()
            .filter(|peer| peer.enabled && peer.allow_chrome)
            .count();
        println!("当前有 {allowed} 个 peer 允许访问本机 Chrome（allow_chrome=on 且 enabled=on）");
    }
    let sys = abx::system::RealSystem;
    if let Err(err) = apply_hub_config_change(&loaded, &sys) {
        eprintln!("警告: 更新 cookie/节点服务失败: {err:#}");
    }
    ExitCode::SUCCESS
}

/// 从统一客户端上传路由中选择一个：`--hub` 可传 uid、当前显示名或地址；仅一个路由时可省略。
fn select_uplink<'a>(
    scope: &str,
    uplinks: &'a [abx::node_client::ClientUplink],
    selector: Option<&str>,
) -> Result<&'a abx::node_client::ClientUplink, ExitCode> {
    if let Some(selector) = selector.map(str::trim).filter(|v| !v.is_empty()) {
        let matches: Vec<&abx::node_client::ClientUplink> = uplinks
            .iter()
            .filter(|uplink| {
                uplink.uid == selector || uplink.name == selector || uplink.address == selector
            })
            .collect();
        return match matches.as_slice() {
            [] => {
                eprintln!(
                    "{scope}: 未找到 uid、名称或地址为 `{selector}` 的 hub（运行 abx node hub list 查看）"
                );
                Err(ExitCode::from(2))
            }
            [only] => Ok(only),
            many => {
                let names: Vec<String> =
                    many.iter().map(|uplink| format!("{} ({})", uplink.name, uplink.uid)).collect();
                eprintln!(
                    "{scope}: hub 选择器 `{selector}` 匹配到多个 hub（{}），请改用 uid 或地址",
                    names.join(", ")
                );
                Err(ExitCode::from(2))
            }
        };
    }
    match uplinks {
        [] => {
            eprintln!("{scope}: 尚未配置 hub，请先执行 `abx node hub add <host[:port]>`");
            Err(ExitCode::from(2))
        }
        [only] => Ok(only),
        many => {
            let names: Vec<String> =
                many.iter().map(|uplink| format!("{} ({})", uplink.name, uplink.uid)).collect();
            eprintln!(
                "{scope}: 配置了多个 hub（{}），请用 --hub <uid|名称|地址> 指定其中一个",
                names.join(", ")
            );
            Err(ExitCode::from(2))
        }
    }
}

#[allow(clippy::needless_pass_by_value)]
fn cmd_connect(
    node: String,
    remote: Option<u16>,
    local: Option<String>,
    hub: Option<String>,
    once: bool,
) -> ExitCode {
    if node.trim().is_empty() {
        eprintln!("abx connect: --node 不能为空");
        return ExitCode::from(2);
    }
    let loaded = match abx::config::load_for_node_client() {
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
    let uplinks = match abx::node_client::resolve_uplinks(&loaded.config.node) {
        Ok(uplinks) => uplinks,
        Err(err) => {
            eprintln!("abx connect: {err}");
            return ExitCode::from(2);
        }
    };
    let selected = match select_uplink("abx connect", &uplinks, hub.as_deref()) {
        Ok(uplink) => uplink.clone(),
        Err(code) => return code,
    };
    if selected.token.trim().is_empty() {
        eprintln!("abx connect: hub `{}` 尚未获批（等待 hub 审批并获取 token）", selected.name);
        return ExitCode::from(2);
    }
    let hub_text = selected.address;
    let token = selected.token;
    let hub_name = selected.name;
    let source_node = selected.source_node;
    let node_key = selected.node_key;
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
        println!("listening on {bound} → node {node}:{remote_port}（hub {hub_name} @ {hub_addr}）");
        abx::tunnel::serve_local_forwarder_with_identity(
            listener,
            hub_addr,
            token,
            source_node,
            node_key,
            node,
            remote_port,
            once,
        )
        .await
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => report_error(false, &err),
    }
}

fn cmd_cookie_pull(node: &str, hub: Option<&str>, no_sync: bool, json: bool) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(json, &err),
    };
    let runtime = match async_runtime() {
        Ok(runtime) => runtime,
        Err(err) => return report_error(json, &anyhow::anyhow!(err)),
    };
    let report = match runtime.block_on(abx::cookie_pull::refresh_source(&loaded, node, hub)) {
        Ok(report) => report,
        Err(err) => return report_error(json, &err),
    };
    let mut state_path = None;
    if !no_sync {
        let options = match abx::cookie_sync::sync_options_for_source(
            &loaded,
            Some(&report.source_uid),
            false,
        ) {
            Ok(options) => options,
            Err(err) => return report_error(json, &err),
        };
        match abx::sync::sync(&options) {
            Ok(outcome) => {
                state_path = Some(outcome.state_path);
            }
            Err(err) => return report_error(json, &err),
        }
    }
    if json {
        let envelope = serde_json::json!({
            "ok": true,
            "data": {
                "sourceUid": report.source_uid,
                "cookies": report.cookies,
                "generatedAt": report.generated_at,
                "hub": report.hub,
                "statePath": state_path,
            }
        });
        println!("{envelope}");
    } else {
        println!(
            "已补拉 source `{}`：{} 条 cookie，快照生成于 {}，经由 hub `{}`",
            report.source_uid,
            report.cookies,
            format_unix_utc(report.generated_at),
            report.hub
        );
        if let Some(path) = state_path {
            println!("已重建 state：{}", path.display());
        }
    }
    ExitCode::SUCCESS
}

fn cmd_sync(source: Option<&str>, force: bool, json: bool) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(json, &err),
    };
    let options = match abx::cookie_sync::sync_options_for_source(&loaded, source, force) {
        Ok(options) => options,
        Err(err) => return report_error(json, &err),
    };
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

fn async_runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("初始化异步运行时失败: {err}"))
}

#[allow(clippy::struct_excessive_bools)]
struct InjectCli {
    source: Option<String>,
    session: Option<String>,
    cdp: Option<String>,
    all_managed: bool,
    no_sync: bool,
    dry_run: bool,
    json: bool,
}

fn cmd_inject(cli: InjectCli) -> ExitCode {
    let InjectCli { source, session, cdp, all_managed, no_sync, dry_run, json } = cli;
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
            let cookies = match load_state_cookies_for_source(&loaded, no_sync, source.as_deref()) {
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
            let cookies = match load_state_cookies_for_source(&loaded, no_sync, source.as_deref()) {
                Ok(cookies) => cookies,
                Err(err) => return report_error(json, &err),
            };
            let mut report = InjectReport::default();
            inject_session(&querier, &session, &cookies, &injector, &mut report).await;
            return finish_inject(&report, json);
        }
        match inject_all_managed(&loaded, no_sync, dry_run, source.as_deref(), &querier, &injector)
            .await
        {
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

fn cmd_watch(source: Option<&str>, interval: Option<u64>, dry_run: bool, json: bool) -> ExitCode {
    let loaded: LoadedConfig = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(json, &err),
    };
    if let Err(err) = abx::cookie_sync::sync_options_for_source(&loaded, source, false) {
        return report_error(json, &err);
    }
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
        source,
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
    node_id: Option<String>,
    description: Option<String>,
    listen: Option<String>,
    advertise: Option<String>,
    cookie_sync: Option<String>,
}

fn cmd_init(cli: InitCli) -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    let opts = abx::init::InitOptions {
        role: cli.r#as,
        dry_run: cli.dry_run,
        node_id: cli.node_id,
        description: cli.description,
        listen: cli.listen,
        advertise: cli.advertise,
        cookie_sync: cli.cookie_sync,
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

fn print_cookie_setup_help() {
    if cfg!(target_os = "macos") {
        println!(
            "abx cookie setup-keychain\n\
\n\
一次性完成 macOS 钥匙串授权并验证 Chrome Cookie 导出：\n\
  1. 为 Chrome Safe Storage 设置 apple-tool partition（会在终端提示输入一次登录密码）\n\
  2. 验证本机 Chrome Cookie 能通过内置读取器成功导出\n\
  3. 写入恢复状态，解除后台 source 导出暂停\n\
\n\
请在 macOS 交互终端中运行；不要把登录密码写入脚本或聊天。\n\
（`abx agentcookie setup` 为兼容别名，已弃用，请改用 `abx cookie setup-keychain`。）"
        );
    } else if cfg!(target_os = "linux") {
        println!(
            "abx cookie setup-keychain\n\
\n\
验证 Linux 本机 Chrome Cookie 导出并解除后台 source 暂停：\n\
  1. 无需输入登录密码；直接验证 Secret Service/keyring 可读并执行一次导出\n\
  2. v10/basic（peanuts）Cookie 不依赖 keyring；v11 Cookie 需要已解锁的 Secret Service（GNOME Keyring/libsecret）\n\
  3. 写入恢复状态，后台导出会自动恢复\n\
\n\
如提示 keyring 已锁定，请先在 Linux 桌面会话登录并解锁系统 keyring。\n\
（`abx agentcookie setup` 为兼容别名，已弃用，请改用 `abx cookie setup-keychain`。）"
        );
    } else {
        println!("abx cookie setup-keychain 仅支持 macOS/Linux（Chrome Cookie source 所在机器）。");
    }
}

fn cmd_cookie_setup_keychain() -> ExitCode {
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    ExitCode::from(abx::cookie_sync::setup_keychain_exit_code(&loaded.paths))
}

fn cmd_agentcookie(args: &[String]) -> ExitCode {
    let is_setup_alias = args.len() == 2 && args[0] == "wizard" && args[1] == "set-keychain-access";
    let asks_help = args.iter().any(|arg| arg == "-h" || arg == "--help");
    if asks_help && (args.first().is_some_and(|arg| arg == "setup" || arg == "wizard")) {
        print_cookie_setup_help();
        return ExitCode::SUCCESS;
    }
    let is_setup = is_setup_alias || (args.len() == 1 && args[0] == "setup");
    if args.first().is_some_and(|arg| arg == "setup") && !is_setup {
        eprintln!(
            "abx agentcookie setup 已弃用且不接受额外参数；请运行 `abx cookie setup-keychain`"
        );
        return ExitCode::from(2);
    }
    if !is_setup {
        eprintln!(
            "abx agentcookie 已移除：abx 已内置 Chrome Cookie 读取器；钥匙串授权请运行 `abx cookie setup-keychain`"
        );
        return ExitCode::from(2);
    }
    eprintln!("提示: `abx agentcookie setup` 已弃用，请改用 `abx cookie setup-keychain`。");
    let loaded = match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => return report_error(false, &err),
    };
    ExitCode::from(abx::cookie_sync::setup_keychain_exit_code(&loaded.paths))
}

fn cmd_skill(command: SkillCommand) -> ExitCode {
    match command {
        SkillCommand::Show { json } => {
            let outcome = abx::skill::show();
            if json {
                let envelope = serde_json::json!({ "ok": true, "data": outcome });
                println!("{envelope}");
            } else {
                print!("{}", outcome.content);
                if !outcome.content.ends_with('\n') {
                    println!();
                }
            }
            ExitCode::SUCCESS
        }
    }
}

fn cmd_doctor(json: bool) -> ExitCode {
    let (loaded, load_error) = match abx::config::load_lenient() {
        Ok(pair) => pair,
        Err(err) => return report_error(json, &err),
    };
    let report =
        abx::doctor::run_doctor_with(&loaded, load_error.as_deref(), &abx::system::RealSystem);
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

#[allow(clippy::too_many_lines)]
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
        if let Some(err) = &report.skill.read_error {
            println!("skill: 读取失败（{}）：{err}", report.skill.path.display());
        } else {
            println!(
                "skill: {}（{}）",
                if report.skill.installed { "已安装" } else { "未安装" },
                report.skill.path.display()
            );
        }
        println!(
            "cookieSources: default={} total={}",
            report.default_cookie_source.as_deref().unwrap_or("-"),
            report.cookie_sources.len()
        );
        for source in &report.cookie_sources {
            println!(
                "  source {}{}: updated_at={} snapshot_at={} cookies={} db={}",
                source.id,
                if source.default { "（默认）" } else { "" },
                source.updated_at.map_or_else(|| "-".to_string(), format_unix_utc),
                source.snapshot_at.map_or_else(|| "-".to_string(), format_unix_utc),
                source.cookies.map_or_else(|| "-".to_string(), |n| n.to_string()),
                source.sidecar_db.display()
            );
        }
        if let Some(state) = &report.cookie_source_state {
            println!(
                "cookieSourceState: status={} updated_at={} last_success_at={}{}",
                state.status.as_str(),
                state.updated_at,
                state.last_success_at.map_or_else(|| "-".to_string(), |t| t.to_string()),
                state
                    .last_error
                    .as_ref()
                    .map_or_else(String::new, |err| format!(" last_error={err}"))
            );
            if let Some(hint) = &state.hint {
                println!("  hint: {hint}");
            }
        }
        println!(
            "node: id={} listen={} hubs={} peers={} token={} node_key={} cookie_sync={} chrome_access={} role={}",
            report.node.id.as_deref().unwrap_or("-"),
            report.node.listen,
            report.node.hubs.len(),
            report.node.peers.len(),
            if report.node.has_network_token { "已配置" } else { "未配置" },
            if report.node.has_node_key { "已配置" } else { "未配置" },
            report.node.cookie_sync.as_str(),
            report.node.chrome_access.as_str(),
            report.node.role.map_or("-", abx_core::config::NodeRole::as_str),
        );
        println!(
            "node description: {}",
            if report.node.description.trim().is_empty() {
                "（未设置）"
            } else {
                report.node.description.as_str()
            }
        );
        for hub in &report.node.hubs {
            println!(
                "  hub {}: address={} token={}",
                hub.name,
                hub.address,
                if hub.has_network_token { "已配置" } else { "未配置" }
            );
        }
        for peer in &report.node.peers {
            println!(
                "  peer {}: {}@{} enabled={} send_cookie={} allow_chrome={}",
                peer.name,
                peer.node_id,
                if peer.hub.is_empty() { "-" } else { &peer.hub },
                if peer.enabled { "on" } else { "off" },
                if peer.send_cookie { "on" } else { "off" },
                if peer.allow_chrome { "on" } else { "off" },
            );
        }
    }
    ExitCode::SUCCESS
}

/// 把 Unix 秒格式化为 UTC 字符串；无效/负数直接显示原值。
fn format_unix_utc(timestamp: i64) -> String {
    if timestamp < 0 {
        return timestamp.to_string();
    }
    let days = timestamp.div_euclid(86_400);
    let seconds = timestamp.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds / 3_600;
    let minute = (seconds % 3_600) / 60;
    let second = seconds % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// Howard Hinnant 的 `civil_from_days`：把 1970-01-01 起的 UTC 天数转成年月日。
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_unix_timestamp_as_utc() {
        assert_eq!(format_unix_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_unix_utc(1_700_000_001), "2023-11-14 22:13:21 UTC");
    }

    #[test]
    fn normalize_hub_address_adds_default_port_7940() {
        assert_eq!(normalize_hub_address("10.66.0.5").unwrap(), "10.66.0.5:7940");
        assert_eq!(normalize_hub_address("10.66.0.5:7941").unwrap(), "10.66.0.5:7941");
        assert_eq!(normalize_hub_address("[::1]").unwrap(), "[::1]:7940");
        assert!(normalize_hub_address("10.66.0.5:0").is_err());
    }
}
