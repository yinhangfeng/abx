//! `abw`：agent-browser 的 wrapper。默认先同步 cookie 再注入 `--state`，可关闭。
//!
//! 纯逻辑（参数解析、拼装与 session 归类）在 `abx_core::wrapper`；这里只做配置加载、
//! 刷新 state、写注册表与 spawn agent-browser。

use std::process::{Command, ExitCode, ExitStatus, Stdio};

use abx::agent_browser::{AgentBrowser, SessionQuerier};
use abx::config::LoadedConfig;
use abx::registry::RegistryStore;
use abx_core::paths::Paths;
use abx_core::wrapper::{
    FLAG_AUTO_CONNECT, FLAG_CDP, LaunchMode, Plan, PlanInput, RemoteSpec, WrapperArgs, build_plan,
    has_flag, is_info_command, is_truthy, parse_args, strip_state_injection,
};

const HELP: &str = "\
abw — agent-browser wrapper（带 abx cookie 同步；默认注入 --state）

用法:
  abw [选项] [--] <agent-browser 参数...>

选项:
  --no-cookie-sync          关闭 cookie 同步：不刷新 state、不注入 --state，
                            并在注册表把该 session 标记为 disabled（watcher 不碰）
                            也可用环境变量 ABX_NO_COOKIE_SYNC=1
  --strict-cookie-sync      state 同步失败时中止（默认只告警并继续启动）
  --remote [PORT|HOST:PORT] 连接 Mac Chrome：展开为 --cdp <PORT> --pin-tab
                            （默认端口取配置 remote.port / ABX_REMOTE_PORT / 9222）
  --node <ID[:PORT]>        经 abx 节点网络连接远端节点 Chrome：先建立本地转发，
                            再展开为 --cdp <本地端口> --pin-tab
                            （hub / token 取配置 [node].hub / [node].network_token，
                            端口缺省取 remote.port / 9222；不能与 --remote /
                            --cdp / --auto-connect / --pin-tab 同时使用）
  -h, --help                显示本帮助
  -V, --version             显示 abw 版本

其余参数（包括 --session、--state、--cdp、--auto-connect、--help 等）原样透传给
agent-browser；`--` 之后的内容一律透传。信息命令 `abw skills get core` /
`abw session id --scope worktree` 不刷新 state、不注入 --state。
";

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        print!("{HELP}");
        return ExitCode::from(2);
    }
    if argv.len() == 1 {
        match argv[0].as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("abw {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => {}
        }
    }
    let mut parsed = match parse_args(&argv) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("abw: {err}");
            return ExitCode::from(2);
        }
    };
    if parsed.pass.is_empty() {
        eprint!("{HELP}");
        return ExitCode::from(2);
    }
    let loaded = load_config_lenient();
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
                return ExitCode::from(1);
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
    let mut plan = make_plan(&loaded, &parsed);
    // 同一 session 已在运行时不要重复传 --state：agent-browser 会重置当前页面。
    if plan.inject_state
        && let Some(session) = plan.session.as_deref()
        && browser.list_sessions().is_ok_and(|sessions| sessions.iter().any(|s| s == session))
    {
        let state_path = loaded.state_path().to_string_lossy().into_owned();
        plan.argv = strip_state_injection(&plan.argv, &state_path);
        plan.inject_state = false;
    }
    if plan.refresh_state {
        match abx::sync::sync(&abx::sync::SyncOptions::from_loaded(&loaded, false)) {
            Ok(_) => {}
            Err(err) => {
                if parsed.strict_cookie_sync {
                    eprintln!("abw: 刷新 cookie state 失败: {err:#}");
                    return ExitCode::from(1);
                }
                eprintln!("abw: 警告：刷新 cookie state 失败（继续启动）: {err:#}");
            }
        }
    }
    if plan.inject_state && !loaded.state_path().exists() {
        if let Some(pos) = plan.argv.iter().position(|arg| arg == "--state") {
            plan.argv.drain(pos..pos + 2);
        }
        plan.inject_state = false;
        eprintln!(
            "abw: 警告：state 文件不存在（{}），本次不注入 --state；请先运行 abx sync",
            loaded.state_path().display()
        );
    }
    if plan.register
        && !plan.info_only
        && let Some(session) = &plan.session
    {
        update_registry(&loaded, session, plan.mode);
    }
    run_browser(&browser, &plan)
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
    let hub = loaded
        .config
        .node
        .hub
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "使用 --node 需要先配置 hub（[node].hub 或环境变量 ABX_NODE_HUB）".to_string()
        })?;
    let token = loaded.config.node.network_token.trim();
    if token.is_empty() {
        return Err(
            "使用 --node 需要节点已加入网络（[node].network_token 尚未获取；请先完成 hub 审批）"
                .to_string(),
        );
    }
    let target_port = node.port_or(loaded.config.remote.port);
    if target_port == 0 {
        return Err("目标端口不能为 0（检查 --node <id:port> 与 remote.port）".to_string());
    }
    let local_port = abx::tunnel::spawn_forwarder_thread(
        hub.to_string(),
        token.to_string(),
        node.node_id.clone(),
        target_port,
    )
    .map_err(|err| format!("启动节点转发失败: {err}"))?;
    parsed.remote = Some(RemoteSpec::Port(local_port));
    parsed.node = None;
    Ok(())
}

fn make_plan(loaded: &LoadedConfig, parsed: &WrapperArgs) -> Plan {
    let env_no_cookie_sync = std::env::var("ABX_NO_COOKIE_SYNC").is_ok_and(|v| is_truthy(&v));
    let env_state_set = std::env::var_os("AGENT_BROWSER_STATE").is_some_and(|v| !v.is_empty());
    let env_session = std::env::var("AGENT_BROWSER_SESSION").ok();
    let state_path = loaded.state_path().to_string_lossy().into_owned();
    let input = PlanInput {
        args: parsed,
        env_no_cookie_sync,
        env_state_set,
        env_session: env_session.as_deref(),
        state_path: &state_path,
        remote_port: loaded.config.remote.port,
    };
    build_plan(&input)
}

fn update_registry(loaded: &LoadedConfig, session: &str, mode: LaunchMode) {
    let store = RegistryStore::new(loaded.paths.registry_path());
    let mut registry = match store.load() {
        Ok(registry) => registry,
        Err(err) => {
            eprintln!("abw: 警告：读取 session 注册表失败（忽略）: {err:#}");
            return;
        }
    };
    let (kind, cookie_sync) = mode.registry_entry();
    let now = u64::try_from(abx::sync::unix_now()).unwrap_or(0);
    registry.set(session, kind, cookie_sync, now);
    if let Err(err) = store.save(&registry) {
        eprintln!("abw: 警告：写入 session 注册表失败（忽略）: {err:#}");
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
