//! `abw`：agent-browser 的 wrapper。默认先同步 cookie 再注入 `--state`，可关闭。
//!
//! 纯逻辑（参数解析、拼装与 session 归类）在 `abx_core::wrapper`；这里只做配置加载、
//! 刷新 state、写注册表与 spawn agent-browser。

use std::net::ToSocketAddrs;
use std::process::{Command, ExitCode, ExitStatus, Stdio};

use abx::agent_browser::{AgentBrowser, SessionQuerier};
use abx::config::LoadedConfig;
use abx::registry::RegistryStore;
use abx_core::paths::Paths;
use abx_core::wrapper::{
    FLAG_AUTO_CONNECT, FLAG_CDP, LaunchMode, Plan, PlanInput, RemoteSpec, SessionScope,
    WrapperArgs, build_plan, has_flag, is_info_command, is_truthy, parse_args,
    resolve_session_name, strip_state_injection,
};

const HELP: &str = "\
--- abw 扩展 ---

abw — agent-browser wrapper（带 abx cookie 同步；默认注入 --state）

用法:
  abw [选项] [--] <agent-browser 参数...>
  abw skill install [--force] [--dry-run]
  abw skill uninstall [--dry-run]

选项:
  --no-cookie-sync          关闭 cookie 同步：不刷新 state、不注入 --state，
                            并在注册表把该 session 标记为 disabled（watcher 不碰）
                            也可用环境变量 ABX_NO_COOKIE_SYNC=1
  --strict-cookie-sync      state 同步失败时中止（默认只告警并继续启动）
  --session-scope <worktree|cwd|git-root|off>
                            未显式传 --session / AGENT_BROWSER_SESSION 时，按所选作用域
                            自动生成 session id（abw-<scope>-<hash>）并注入 --session；
                            off 显式关闭；也可用环境变量 ABX_SESSION_SCOPE 设置
  --cookie-source <SOURCE>  使用 sink 上指定 source 的 cookie（默认用 sink 的默认 source；
                            也可用环境变量 ABX_COOKIE_SOURCE；非默认 source 的 state 独立存放）
  --remote [PORT|HOST:PORT] 连接 Mac Chrome：展开为 --cdp <PORT> --pin-tab
                            （默认端口取配置 remote.port / ABX_REMOTE_PORT / 9222）
  --node [<HUB>/]<ID[:PORT]> 经 abx 节点网络连接远端节点 Chrome：先建立本地转发，
                            再展开为 --cdp <本地端口> --pin-tab
                            （只配置一个 hub 时可省略 <HUB>/，多 hub 时用它选择
                            经哪个已配置 hub 路由；端口缺省取 remote.port / 9222；
                            不能与 --remote / --cdp / --auto-connect / --pin-tab 同时使用）
  --list-nodes [--hub <HUB>] [--all] [--json]
                            查询当前可连接的节点 Chrome（默认只显示 online 且允许访问的节点；
                            --all 同时显示离线/被拒绝节点及原因）
  --list-cookie-sources [--json]
                            查询 sink 上可用的 cookie source 与默认 source
  -h, --help                显示 agent-browser --help 与 abw 扩展（本页）
  -V, --version             显示 abw 版本

子命令:
  skill install|uninstall   管理改版 agent-browser skill（见 abw skill --help）

其余参数（包括 --session、--state、--cdp、--auto-connect 以及 `<子命令> --help` 等）
原样透传给 agent-browser；`--` 之后的内容一律透传。信息命令 `abw skills get core` /
`abw session id --scope worktree` 不刷新 state、不注入 --state。
";

const SKILL_HELP: &str = "\
abw skill — 管理 abw 改版 agent-browser skill

用法:
  abw skill install [--force] [--dry-run]
      读取官方 agent-browser skill（找不到时用内置副本），把 agent-browser 替换为 abw、
      追加 abx 扩展章节，写入 ~/.agents/skills/agent-browser/SKILL.md。
      已存在时需 --force（覆盖前先备份为 SKILL.md.bak.<ts>）；--dry-run 只打印摘要。
  abw skill uninstall [--dry-run]
      恢复最新 SKILL.md.bak.* 备份；没有备份则删除 SKILL.md。
  abw skill --help
      显示本帮助
";

fn print_help(exit: ExitCode) -> ExitCode {
    let loaded = load_config_lenient();
    match AgentBrowser::resolve(&loaded) {
        Ok(browser) => match browser.run_output(&["--help"]) {
            Ok(browser_help) => {
                print!("{browser_help}");
                if !browser_help.ends_with('\n') {
                    println!();
                }
                println!();
            }
            Err(err) => eprintln!("abw: 警告：无法获取 agent-browser --help: {err:#}"),
        },
        Err(err) => eprintln!("abw: 警告：{err:#}"),
    }
    print!("{HELP}");
    exit
}

#[allow(clippy::too_many_lines)]
fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        return print_help(ExitCode::from(2));
    }
    if argv.len() == 1 {
        match argv[0].as_str() {
            "-h" | "--help" => return print_help(ExitCode::SUCCESS),
            "-V" | "--version" => {
                println!("abw {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => {}
        }
    }
    if argv.first().is_some_and(|arg| arg == "skill") {
        return run_skill_command(&argv[1..]);
    }
    let mut parsed = match parse_args(&argv) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("abw: {err}");
            return ExitCode::from(2);
        }
    };
    if parsed.list_nodes || parsed.list_cookie_sources {
        if !parsed.pass.is_empty() {
            eprintln!("abw: 查询选项不接受额外参数：{}", parsed.pass.join(" "));
            return ExitCode::from(2);
        }
        let loaded = load_config_lenient();
        return if parsed.list_nodes {
            run_list_nodes(&loaded, &parsed)
        } else {
            run_list_cookie_sources(&loaded, &parsed)
        };
    }
    if parsed.pass.is_empty() {
        eprint!("{HELP}");
        return ExitCode::from(2);
    }
    let loaded = load_config_lenient();
    let cookie_source = match resolve_cookie_source(&parsed) {
        Ok(source) => source,
        Err(err) => {
            eprintln!("abw: {err}");
            return ExitCode::from(2);
        }
    };
    if let Some(source) = cookie_source.as_deref()
        && let Err(err) = validate_available_cookie_source(&loaded, source)
    {
        eprintln!("abw: {err}");
        return ExitCode::from(2);
    }
    let sync_options =
        match abx::cookie_sync::sync_options_for_source(&loaded, cookie_source.as_deref(), false) {
            Ok(options) => options,
            Err(err) => {
                eprintln!("abw: {err:#}");
                return ExitCode::from(2);
            }
        };
    if let Some(node) = parsed.node.clone()
        && !is_info_command(&parsed.pass)
    {
        if let Some(err) = node_arg_conflict(&parsed) {
            eprintln!("abw: {err}");
            return ExitCode::from(2);
        }
        match prepare_node_forward(&loaded, &node, &mut parsed) {
            Ok(()) => {}
            Err(err) => {
                eprintln!("abw: {err}");
                return ExitCode::from(2);
            }
        }
    }
    let browser = match AgentBrowser::resolve(&loaded) {
        Ok(browser) => browser,
        Err(err) => {
            eprintln!("abw: {err:#}");
            eprintln!(
                "提示：安装 agent-browser（npm i -g agent-browser），或设置 ABX_AGENT_BROWSER 指向真实可执行文件"
            );
            return ExitCode::from(127);
        }
    };
    let state_path_text = sync_options.state_path.to_string_lossy().into_owned();
    let env_session = std::env::var("AGENT_BROWSER_SESSION").ok();
    let session_scope = match resolve_session_scope(&parsed) {
        Ok(scope) => scope,
        Err(err) => {
            eprintln!("abw: {err}");
            return ExitCode::from(2);
        }
    };
    let auto_session = if let Some(scope) =
        session_scope.filter(|scope| *scope != SessionScope::Off)
        && !is_info_command(&parsed.pass)
        && resolve_session_name(&parsed.pass, env_session.as_deref()).is_none()
    {
        derive_scoped_session(&browser, scope)
    } else {
        None
    };
    let mut plan = make_plan(&loaded, &parsed, &state_path_text, auto_session.as_deref());
    // 同一 session 已在运行时不要重复传 --state：agent-browser 会重置当前页面。
    if plan.inject_state
        && let Some(session) = plan.session.as_deref()
        && browser.list_sessions().is_ok_and(|sessions| sessions.iter().any(|s| s == session))
    {
        plan.argv = strip_state_injection(&plan.argv, &state_path_text);
        plan.inject_state = false;
    }
    if plan.refresh_state {
        match abx::sync::sync(&sync_options) {
            Ok(outcome) => {
                if cookie_source.is_some() && !outcome.sidecar_exists {
                    eprintln!(
                        "abw: cookie source `{}` 尚无快照（{} 不存在）",
                        cookie_source.as_deref().unwrap_or_default(),
                        sync_options.sidecar_db.display()
                    );
                    return ExitCode::from(1);
                }
            }
            Err(err) => {
                if parsed.strict_cookie_sync {
                    eprintln!("abw: 刷新 cookie state 失败: {err:#}");
                    return ExitCode::from(1);
                }
                eprintln!("abw: 警告：刷新 cookie state 失败（继续启动）: {err:#}");
            }
        }
    }
    if plan.inject_state && !sync_options.state_path.exists() {
        if let Some(pos) = plan.argv.iter().position(|arg| arg == "--state") {
            plan.argv.drain(pos..pos + 2);
        }
        plan.inject_state = false;
        eprintln!(
            "abw: 警告：state 文件不存在（{}），本次不注入 --state；请先运行 abx sync",
            sync_options.state_path.display()
        );
    }
    if plan.register
        && !plan.info_only
        && let Some(session) = &plan.session
    {
        let normalized = abx::cookie_sync::normalized_source_key(&loaded, cookie_source.as_deref())
            .ok()
            .flatten();
        update_registry(&loaded, session, plan.mode, normalized.as_deref());
    }
    run_browser(&browser, &plan)
}

fn run_skill_command(args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        eprint!("{SKILL_HELP}");
        return ExitCode::from(2);
    };
    if matches!(sub, "-h" | "--help") && args.len() == 1 {
        print!("{SKILL_HELP}");
        return ExitCode::SUCCESS;
    }
    match sub {
        "install" => run_skill_install(&args[1..]),
        "uninstall" => run_skill_uninstall(&args[1..]),
        other => {
            eprintln!("abw skill: 未知子命令 `{other}`");
            eprint!("{SKILL_HELP}");
            ExitCode::from(2)
        }
    }
}

fn run_skill_install(args: &[String]) -> ExitCode {
    let mut force = false;
    let mut dry_run = false;
    for arg in args {
        match arg.as_str() {
            "--force" => force = true,
            "--dry-run" => dry_run = true,
            "-h" | "--help" => {
                print!("{SKILL_HELP}");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("abw skill install: 未知参数 `{other}`");
                return ExitCode::from(2);
            }
        }
    }
    let loaded = load_config_lenient();
    let opts = abx::skill::SkillInstallOptions { force, dry_run };
    match abx::skill::install(&loaded, &opts, None, &abx::system::RealSystem) {
        Ok(outcome) => {
            if outcome.dry_run {
                let preview = abx::skill::preview_abw_skill(&loaded);
                let lines = preview.content.lines().count();
                println!(
                    "[dry-run] 将写入 skill：{}（{} 行，{} 字节，底稿：{}）",
                    outcome.path.display(),
                    lines,
                    preview.content.len(),
                    preview.source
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
        Err(err) => {
            eprintln!("abw skill install: {err:#}");
            ExitCode::from(1)
        }
    }
}

fn run_skill_uninstall(args: &[String]) -> ExitCode {
    let mut dry_run = false;
    for arg in args {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "-h" | "--help" => {
                print!("{SKILL_HELP}");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("abw skill uninstall: 未知参数 `{other}`");
                return ExitCode::from(2);
            }
        }
    }
    let loaded = load_config_lenient();
    match abx::skill::uninstall(&loaded, dry_run, &abx::system::RealSystem) {
        Ok(outcome) => {
            let prefix = if outcome.dry_run { "[dry-run] " } else { "" };
            if outcome.preserved_unmanaged {
                println!("{prefix}保留非 abx 管理的 skill：{}（未删除）", outcome.path.display());
            } else if !outcome.changed {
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
        Err(err) => {
            eprintln!("abw skill uninstall: {err:#}");
            ExitCode::from(1)
        }
    }
}

fn load_config_lenient() -> LoadedConfig {
    match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => {
            eprintln!("abw: 警告：配置加载失败（{err:#}），使用默认配置");
            let home = std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map_or_else(|| std::path::PathBuf::from("."), std::path::PathBuf::from);
            LoadedConfig {
                config: abx_core::config::Config::default(),
                paths: Paths::resolve(&home, |_| None),
                rules: abx_core::config::DomainRules::default(),
                max_cookies: abx_core::config::DEFAULT_COOKIE_MAX,
            }
        }
    }
}

/// `--node` 与显式端点参数互斥（`--node` 自己会展开 `--cdp <本地端口> --pin-tab`）。
fn node_arg_conflict(parsed: &WrapperArgs) -> Option<String> {
    if parsed.remote.is_some() {
        return Some("--node 不能与 --remote 同时使用".to_string());
    }
    if has_flag(&parsed.pass, FLAG_CDP) {
        return Some(
            "--node 不能与 --cdp 同时使用（--node 会展开为 --cdp <本地端口>）".to_string(),
        );
    }
    if has_flag(&parsed.pass, FLAG_AUTO_CONNECT) {
        return Some("--node 不能与 --auto-connect 同时使用".to_string());
    }
    if has_flag(&parsed.pass, "--pin-tab") {
        return Some("--node 不能与 --pin-tab 同时使用（--node 会展开为 --pin-tab）".to_string());
    }
    None
}

/// 为 `--node` 建立到远端 node 的本地 TCP 转发，并把参数改写成指向本地端口的 `--remote`。
fn prepare_node_forward(
    loaded: &LoadedConfig,
    node: &abx_core::wrapper::NodeSpec,
    parsed: &mut WrapperArgs,
) -> Result<(), String> {
    let hubs = &loaded.config.node.hubs;
    let hub = if let Some(selector) = node.hub.as_deref() {
        hubs.iter()
            .find(|hub| hub.name == selector || hub.address == selector)
            .ok_or_else(|| {
                format!(
                    "未找到 hub `{selector}`（可用 abx node hub list 查看；--node 写法为 <hub>/<node>）"
                )
            })?
    } else {
        match hubs.as_slice() {
            [] => {
                return Err(
                    "使用 --node 需要先添加 hub（abx node hub add <name> <host:port>）".to_string()
                );
            }
            [only] => only,
            many => {
                let names: Vec<&str> = many.iter().map(|hub| hub.name.as_str()).collect();
                return Err(format!(
                    "配置了多个 hub（{}），请用 --node <hub>/{} 指定（例如 {}:{}）",
                    names.join(", "),
                    node.node_id,
                    many[0].name,
                    node.node_id
                ));
            }
        }
    };
    let token = hub.network_token.trim();
    if token.is_empty() {
        return Err(format!(
            "使用 --node 需要 hub `{}` 已完成审批并获取 token（等待 hub 管理员执行 abx hub approve）",
            hub.name
        ));
    }
    let target_port = node.port_or(loaded.config.remote.port);
    if target_port == 0 {
        return Err("目标端口不能为 0（检查 --node <id:port> 与 remote.port）".to_string());
    }
    let source_node = loaded
        .config
        .node
        .id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "使用 --node 需要配置 [node].id（作为发起节点身份申请 Chrome 授权）".to_string()
        })?;
    let root_key = loaded
        .config
        .node
        .node_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "使用 --node 需要配置 [node].node_key，请先执行 `abx init`".to_string())?;
    let node_key = abx::tunnel::enroll::derive_hub_node_key(root_key, &hub.name);
    let local_port = abx::tunnel::spawn_forwarder_thread_with_identity(
        hub.address.clone(),
        token.to_string(),
        source_node.to_string(),
        node_key,
        node.node_id.clone(),
        target_port,
    )
    .map_err(|err| format!("启动节点转发失败: {err}"))?;
    parsed.remote = Some(RemoteSpec::Port(local_port));
    parsed.node = None;
    Ok(())
}

fn validate_available_cookie_source(loaded: &LoadedConfig, source: &str) -> Result<(), String> {
    let statuses = abx::cookie_sync::collect_source_statuses(loaded, &abx::system::RealSystem);
    if statuses.iter().any(|status| status.id == source) {
        return Ok(());
    }
    let available: Vec<String> =
        statuses
            .iter()
            .map(|status| {
                if status.default {
                    format!("{}（默认）", status.id)
                } else {
                    status.id.clone()
                }
            })
            .collect();
    let default = abx::cookie_sync::default_source(loaded).unwrap_or_else(|| "（无）".to_string());
    Err(format!(
        "未知的 cookie source `{source}`；可用 source: {}；默认 source: {default}（可用 `abw --list-cookie-sources` 查看）",
        if available.is_empty() { "（无）".to_string() } else { available.join(", ") }
    ))
}

fn resolve_hub_socket(hub: &abx_core::config::NodeHub) -> Result<std::net::SocketAddr, String> {
    let hp = abx_core::parse_host_port(&hub.address)
        .map_err(|err| format!("hub `{}` 地址非法 `{}`: {err}", hub.name, hub.address))?;
    (hp.host.as_str(), hp.port)
        .to_socket_addrs()
        .map_err(|err| format!("解析 hub `{}` 地址 `{}` 失败: {err}", hub.name, hub.address))?
        .next()
        .ok_or_else(|| format!("解析 hub `{}` 地址 `{}` 未得到结果", hub.name, hub.address))
}

#[allow(clippy::too_many_lines)]
fn run_list_nodes(loaded: &LoadedConfig, parsed: &WrapperArgs) -> ExitCode {
    let hubs = &loaded.config.node.hubs;
    let selected: Vec<&abx_core::config::NodeHub> = if let Some(selector) =
        parsed.list_hub.as_deref()
    {
        let matched: Vec<_> =
            hubs.iter().filter(|hub| hub.name == selector || hub.address == selector).collect();
        if matched.is_empty() {
            eprintln!("abw: 未找到 hub `{selector}`（可用 `abx node hub list` 查看已配置 hub）");
            return ExitCode::from(2);
        }
        matched
    } else {
        hubs.iter().collect()
    };
    if selected.is_empty() {
        eprintln!("abw: 尚未配置 hub（先执行 `abx node hub add <name> <host:port>` 并完成审批）");
        return ExitCode::from(2);
    }
    let source_node = loaded
        .config
        .node
        .id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let root_key = loaded
        .config
        .node
        .node_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let (Some(source_node), Some(root_key)) = (source_node, root_key) else {
        eprintln!("abw: 配置缺少 [node].id 或 [node].node_key；请先执行 `abx init`");
        return ExitCode::from(2);
    };
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("abw: 初始化运行时失败: {err}");
            return ExitCode::from(1);
        }
    };
    let mut entries: Vec<serde_json::Value> = Vec::new();
    let mut errors: Vec<serde_json::Value> = Vec::new();
    let mut any_ok = false;
    for hub in selected {
        let token = hub.network_token.trim();
        if token.is_empty() {
            errors.push(serde_json::json!({
                "hub": hub.name,
                "error": "尚未获取 hub token（等待 hub 管理员执行 abx hub approve）",
            }));
            continue;
        }
        let socket = match resolve_hub_socket(hub) {
            Ok(socket) => socket,
            Err(err) => {
                errors.push(serde_json::json!({ "hub": hub.name, "error": err }));
                continue;
            }
        };
        let node_key = abx::tunnel::enroll::derive_hub_node_key(&root_key, &hub.name);
        match runtime.block_on(abx::tunnel::list_chrome_nodes(
            socket,
            token,
            &source_node,
            &node_key,
        )) {
            Ok(nodes) => {
                any_ok = true;
                for node in nodes {
                    if !(parsed.list_all || (node.online && node.allowed)) {
                        continue;
                    }
                    entries.push(serde_json::json!({
                        "hub": hub.name,
                        "nodeId": node.node_id,
                        "online": node.online,
                        "allowed": node.allowed,
                        "chromePort": node.chrome_port,
                        "chromeListening": node.chrome_listening,
                        "message": node.message,
                    }));
                }
            }
            Err(err) => errors.push(serde_json::json!({
                "hub": hub.name,
                "error": format!("{err:#}"),
            })),
        }
    }
    entries.sort_by(|a, b| {
        (a["hub"].as_str().unwrap_or_default(), a["nodeId"].as_str().unwrap_or_default())
            .cmp(&(b["hub"].as_str().unwrap_or_default(), b["nodeId"].as_str().unwrap_or_default()))
    });
    errors.sort_by(|a, b| {
        a["hub"].as_str().unwrap_or_default().cmp(b["hub"].as_str().unwrap_or_default())
    });
    let ok = any_ok && errors.is_empty();
    if parsed.list_json {
        let envelope = serde_json::json!({
            "ok": ok,
            "data": { "nodes": entries },
            "errors": errors,
        });
        println!("{envelope}");
    } else {
        if entries.is_empty() {
            if parsed.list_all {
                println!("没有可查询的节点（仅显示已批准节点）");
            } else {
                println!("没有可连接的节点 Chrome（使用 --all 查看离线或被拒绝的节点）");
            }
        } else {
            println!(
                "HUB              NODE               ONLINE  ALLOWED  CHROME           MESSAGE"
            );
            for entry in &entries {
                let chrome = match (
                    entry.get("chromePort").and_then(serde_json::Value::as_u64),
                    entry.get("chromeListening").and_then(serde_json::Value::as_bool),
                ) {
                    (Some(port), Some(true)) => format!("127.0.0.1:{port}"),
                    (Some(port), _) => format!("127.0.0.1:{port} (未监听)"),
                    _ => "-".to_string(),
                };
                println!(
                    "{:<16} {:<18} {:<7} {:<8} {:<16} {}",
                    entry.get("hub").and_then(serde_json::Value::as_str).unwrap_or("-"),
                    entry.get("nodeId").and_then(serde_json::Value::as_str).unwrap_or("-"),
                    if entry.get("online").and_then(serde_json::Value::as_bool).unwrap_or(false) {
                        "on"
                    } else {
                        "off"
                    },
                    if entry.get("allowed").and_then(serde_json::Value::as_bool).unwrap_or(false) {
                        "on"
                    } else {
                        "off"
                    },
                    chrome,
                    entry.get("message").and_then(serde_json::Value::as_str).unwrap_or(""),
                );
            }
        }
        for error in &errors {
            eprintln!(
                "abw: 警告: hub `{}`: {}",
                error.get("hub").and_then(serde_json::Value::as_str).unwrap_or("-"),
                error.get("error").and_then(serde_json::Value::as_str).unwrap_or("查询失败"),
            );
        }
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::from(1) }
}

fn run_list_cookie_sources(loaded: &LoadedConfig, parsed: &WrapperArgs) -> ExitCode {
    if parsed.list_hub.is_some() || parsed.list_all {
        eprintln!("abw: --list-cookie-sources 不支持 --hub/--all（仅支持 --json 选项）");
        return ExitCode::from(2);
    }
    let statuses = abx::cookie_sync::collect_source_statuses(loaded, &abx::system::RealSystem);
    let default = abx::cookie_sync::default_source(loaded);
    if parsed.list_json {
        let envelope = serde_json::json!({
            "ok": true,
            "data": {
                "default": default,
                "sources": statuses,
            }
        });
        println!("{envelope}");
        return ExitCode::SUCCESS;
    }
    if statuses.is_empty() {
        println!(
            "尚未收到任何 cookie source 快照；默认 source: {}",
            default.as_deref().unwrap_or("（无）")
        );
        return ExitCode::SUCCESS;
    }
    println!("ID                   DEFAULT  UPDATED_AT  SIDECAR");
    for status in &statuses {
        println!(
            "{:<20} {:<8} {:<11} {}",
            status.id,
            if status.default { "yes" } else { "no" },
            status.updated_at.map_or_else(|| "-".to_string(), |ts| ts.to_string()),
            status.sidecar_db.display(),
        );
    }
    println!("默认 source: {}", default.as_deref().unwrap_or("（无）"));
    ExitCode::SUCCESS
}

fn resolve_cookie_source(parsed: &WrapperArgs) -> Result<Option<String>, String> {
    let raw = parsed
        .cookie_source
        .clone()
        .or_else(|| std::env::var("ABX_COOKIE_SOURCE").ok())
        .filter(|value| !value.trim().is_empty());
    let Some(raw) = raw else {
        return Ok(None);
    };
    let id = raw.trim();
    if id == "default" {
        return Ok(None);
    }
    abx::cookie_sync::validate_source_id(id).map_err(|err| err.to_string())?;
    Ok(Some(id.to_string()))
}

fn resolve_session_scope(parsed: &WrapperArgs) -> Result<Option<SessionScope>, String> {
    if let Some(scope) = parsed.session_scope {
        return Ok(Some(scope));
    }
    let raw = std::env::var("ABX_SESSION_SCOPE").ok();
    let Some(raw) = raw.filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };
    SessionScope::parse(&raw).map(Some).ok_or_else(|| {
        format!("无效的 ABX_SESSION_SCOPE 取值 `{raw}`（可选 worktree、cwd、git-root、off）")
    })
}

fn derive_scoped_session(browser: &AgentBrowser, scope: SessionScope) -> Option<String> {
    let scope_name = scope.as_str();
    let prefix = scope.session_prefix();
    match browser.run_output(&["session", "id", "--scope", scope_name, "--prefix", &prefix]) {
        Ok(output) => {
            let id = output.trim();
            if !id.is_empty()
                && id.chars().all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
            {
                Some(id.to_string())
            } else {
                eprintln!(
                    "abw: 警告：agent-browser 返回的 session id 非法（{id:?}），本次不启用自动 session"
                );
                None
            }
        }
        Err(err) => {
            eprintln!("abw: 警告：无法生成 {scope_name} session id（忽略）: {err:#}");
            None
        }
    }
}

fn make_plan(
    loaded: &LoadedConfig,
    parsed: &WrapperArgs,
    state_path: &str,
    auto_session: Option<&str>,
) -> Plan {
    let env_no_cookie_sync = std::env::var("ABX_NO_COOKIE_SYNC").is_ok_and(|v| is_truthy(&v));
    let env_state_set = std::env::var_os("AGENT_BROWSER_STATE").is_some_and(|v| !v.is_empty());
    let env_session = std::env::var("AGENT_BROWSER_SESSION").ok();
    let input = PlanInput {
        args: parsed,
        env_no_cookie_sync,
        env_state_set,
        env_session: env_session.as_deref(),
        auto_session,
        state_path,
        remote_port: loaded.config.remote.port,
    };
    build_plan(&input)
}

fn update_registry(
    loaded: &LoadedConfig,
    session: &str,
    mode: LaunchMode,
    cookie_source: Option<&str>,
) {
    let store = RegistryStore::new(loaded.paths.registry_path());
    let (kind, cookie_sync) = mode.registry_entry();
    let now = u64::try_from(abx::sync::unix_now()).unwrap_or(0);
    if let Err(err) = store.update(|registry| {
        registry.set_with_source(session, kind, cookie_sync, cookie_source, now);
        Ok(())
    }) {
        eprintln!("abw: 警告：更新 session 注册表失败（忽略）: {err:#}");
    }
}

fn run_browser(browser: &AgentBrowser, plan: &Plan) -> ExitCode {
    let status = Command::new(browser.path())
        .args(&plan.argv)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();
    match status {
        Ok(status) => ExitCode::from(exit_code_of(status)),
        Err(err) => {
            eprintln!("abw: 启动 agent-browser 失败（{}）: {err}", browser.path().display());
            let code = if err.kind() == std::io::ErrorKind::NotFound { 127 } else { 1 };
            ExitCode::from(code)
        }
    }
}

fn exit_code_of(status: ExitStatus) -> u8 {
    if let Some(code) = status.code() {
        return u8::try_from(code).unwrap_or(if code < 0 { 1 } else { 255 });
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return u8::try_from(signal.saturating_add(128)).unwrap_or(1);
        }
    }
    1
}
