//! `abw`：agent-browser 的 wrapper。`--state node:<source-uid>` 使用一次性远端 Cookie
//! 快照；`--profile node:<source-uid>` 使用自动创建并随远端快照更新的托管 Chrome profile；
//! 省略时不注入远端 Cookie。
//!
//! 纯逻辑（参数解析、拼装与 session 归类）在 `abx_core::wrapper`；这里只做配置加载、
//! 刷新 state、写注册表与 spawn agent-browser。

use std::net::ToSocketAddrs;
use std::path::PathBuf;
use std::process::{Command, ExitCode, ExitStatus, Stdio};

use abx::agent_browser::{AgentBrowser, SessionQuerier};
use abx::config::LoadedConfig;
use abx::registry::RegistryStore;
use abx_core::paths::Paths;
use abx_core::registry::{Registry, SessionEntry, SessionKind};
use abx_core::wrapper::{
    FLAG_AUTO_CONNECT, FLAG_CDP, FLAG_PROFILE, FLAG_STATE, Plan, PlanInput, SessionScope,
    WrapperArgs, build_plan, build_profile_bootstrap_argv, has_flag, has_session_flag,
    is_close_all_command, is_close_command, is_info_command, is_truthy, is_valid_hub_selector,
    is_valid_source_uid, parse_args, resolve_session_name, strip_state_injection,
    validate_env_state_conflicts,
};

const HELP: &str = "\
--- abw 扩展 ---

abw — agent-browser wrapper（按需准备远端 Cookie state / 托管 profile）

用法:
  abw [选项] [--] <agent-browser 参数...>
  abw nodes [--hub <HUB>] [--all] [--json]
  abw cookie-sources [--json]
  abw skill install [--force] [--dry-run]
  abw skill uninstall [--dry-run]

术语:
  source / node:<uid>  某个节点的 Cookie 来源（稳定 uid，见 `abw cookie-sources`）
  --cdp node://…       连接该节点上运行的 Chrome（外部目标，不注入 Cookie）
  default              agent-browser 的缺省 session 名（未传 --session 时使用）

Cookie 来源（二选一；省略时不注入任何远端 Cookie）:
  --state node:<SOURCE_UID>
                            一次性使用指定远端 source 节点在 sink 上的 Cookie 快照：
                            abw 刷新 state 后替换为原生 `--state <state 缓存路径>`。
                            不创建持久 profile，适合一次性自动化命令。
                            同一 session 的后续命令不重复传 --state（避免重置页面），
                            仍按该来源由 `abx watch` 续注；活跃 session 只能继续同一
                            source：换成别的 source，或注册表没有记录其来源（--cdp /
                            原生 --profile / 旧版本启动）都会被拒绝（退出码 2），
                            需先 close 或换新的 --session。
  --profile node:<SOURCE_UID>
                            使用指定远端 source 节点的托管 Chrome profile：
                            自动创建于 <data_dir>/profiles/node/<SOURCE_UID>，
                            启动前加载最新 Cookie 快照，运行中由 `abx watch` 增量更新；
                            远端同名 Cookie 覆盖本地，本地独有的 Cookie 与非 Cookie 数据保留。
                            不向 agent-browser 透传 `node:` 参数，实际传入 `--profile <路径>`。
                            profile 独占：同一活跃 session 必须复用同一 profile；占用冲突、
                            切换 profile 或改用 --state 接管会被拒绝（退出码 2）；无法确认
                            活跃 session（session list 失败）时 fail-closed 退出 2。
                            仍在占用托管 profile 的活跃 session 不能直接切到外部目标
                            （--cdp/--auto-connect）或原生 --profile：
                            会先要求 close，避免 profile 占用记录提前释放。
                            未指定 --session 时按 agent-browser 默认 session 记录归属。
                            注意：`--profile node:` 曾表示一次性 --state，旧脚本请改用
                            `--state node:<SOURCE_UID>`。
  省略时不注入任何远端 Cookie，也不再默认使用首个 source。本机 Chrome profile 请使用原生
  --profile <name|path>（如 `abw --profile Default --session s ...`，原样透传）或原生
  --state <path>，也可用 --cdp <port|url> / --auto-connect 连接运行中 Chrome；不再支持
  --cookie-source、ABX_COOKIE_SOURCE、@local 或本机节点 id。

Cookie 同步开关（session 级）:
  --no-cookie-sync          关闭该 session 的 Cookie 快照刷新/注入，并记为 disabled；
                            之后在同一 session 上再用 --state/--profile node:<uid> 即可恢复。
                            与节点选择器、--strict-cookie-sync、外部目标互斥（退出码 2）
  --strict-cookie-sync      快照刷新或 profile 初始化失败时中止（默认告警并继续）；
                            未指定 --state/--profile node:<uid> 时没有可校验步骤，会提示已忽略

外部 Chrome 目标（连接原浏览器，不导出/不注入 Cookie，也不新起浏览器）:
  --cdp <PORT|URL>          透传给 agent-browser 连接已有 Chrome；需要固定 tab 时
                            自行追加 --pin-tab（abw 不再自动注入，也不拦截）
  --cdp node://[<HUB>/]<ID>[:PORT]
                            经 abx 节点网络连接远端节点 Chrome：为当前 session 维护一个
                            仅监听 127.0.0.1 的常驻本地转发器，同一 session 访问同一目标时
                            后续命令复用同一端口；若目标节点返回 DevToolsActivePort 中的
                            WebSocket 路径则自动改用，否则展开为 --cdp <本地端口>。
                            省略端口时取 remote.port / ABX_REMOTE_PORT / 9222。
                            是否固定 tab 由你决定：需要时自行追加 --pin-tab。
                            Chrome 144+ 的远程调试授权按 CDP 连接确认一次：新 session、
                            close 后重开或连接重建时会再次弹窗，请手动点击“允许”
  --auto-connect            透传给 agent-browser 自动发现已有 Chrome（同样属于外部目标）
  以上外部目标只能选一种，且不能与任何 Cookie 参数或显式 --state 同时使用
  （--remote / --node 已移除：本机改用 --cdp <port> 或 --auto-connect，
   节点改用 --cdp node://<id>）。
  （远端 Chrome 里的 Cookie 只能由目标节点本机产生，abw 无法跨机注入 state）。

Session:
  --session-scope <worktree|cwd|git-root|off>
                            未显式传 --session / AGENT_BROWSER_SESSION 时，按所选作用域
                            自动生成 session id（abw-<scope>-<hash>）并注入 --session；
                            off 显式关闭；也可用环境变量 ABX_SESSION_SCOPE 设置
  close / close --all       关闭当前 / 全部 agent-browser session；无论浏览器退出码如何
                            都会尽力停止对应的 node:// 常驻转发器并清理元数据
  -h, --help                显示 agent-browser --help 与 abw 扩展（本页）
  -V, --version             显示 abw 版本

查询子命令:
  abw nodes [--hub <HUB>] [--all] [--json]
                            查询当前可连接的节点 Chrome（默认只显示 online 且允许访问的节点；
                            --all 同时显示离线/被拒绝节点及原因）
  abw cookie-sources [--json]
                            查询 sink 上可用的 cookie source（供 --state node:<source-uid> /
                            --profile node:<source-uid> 选择；ABX_DEFAULT 仅影响未指定
                            --source 的 abx sync/watch/inject）

其他子命令:
  skill install|uninstall   管理改版 agent-browser skill（见 abw skill --help）

默认行为: 未指定 `--state node:<source-uid>` / `--profile node:<source-uid>` 时不读取、
刷新或注入任何远端 Cookie。`--state node:` 刷新对应 source 快照并给新建受管 session
一次性注入 `--state`（之后由 `abx watch` 按 cookieSource 续注）；`--profile node:` 使用
托管 profile，启动前用最新快照 bootstrap，已运行 session 的后续命令不重复注入/初始化。
原生 `--profile <name|path>` 原样透传给 agent-browser，不触发远端 Cookie 注入。
显式 --state / AGENT_BROWSER_STATE 不会被覆盖。
其余参数（包括 --session、--state、`<子命令> --help` 等）原样透传给 agent-browser；
`--` 之后的内容一律透传。信息命令 `abw skills get core` /
`abw session id --scope worktree` 不刷新 state、不注入 --state。

退出码: 0 成功；1 运行期失败（无快照、strict 下刷新/初始化失败、查询部分失败）；
2 用法/配置/冲突/未知 source；127 找不到 agent-browser。

常驻转发器在无活跃本地连接 1 小时后自动退出（ABX_FORWARD_IDLE_SECS 可调整秒数，
0 表示禁用空闲回收）；通过 abw 执行 close / close --all 时会立即停止。同一 session
切到本机/--cdp 目标时也会回收旧转发器；ws 路径或节点 uid 迟到解析只原地
更新元数据，不更换本地端口；元数据被删除或替换时转发器会自清理退出。
";

const USAGE: &str = "\
用法:
  abw [选项] [--] <agent-browser 参数...>
  abw nodes [--hub <HUB>] [--all] [--json]
  abw cookie-sources [--json]
  abw skill install [--force] [--dry-run]
  abw skill uninstall [--dry-run]
运行 `abw --help` 查看完整帮助（含 agent-browser 帮助）。
";

const NODES_HELP: &str = "\
abw nodes — 查询当前可连接的节点 Chrome

用法:
  abw nodes [--hub <HUB>] [--all] [--json]

选项:
  --hub <HUB>  只查询指定 hub（稳定 uid、当前显示名或地址；默认查询所有已配置 hub）
  --all        同时显示离线/被拒绝节点及原因（默认只显示 online 且允许访问的节点）
  --json       输出 JSON envelope（ok/data/errors）
  -h, --help   显示本帮助

COOKIE 列显示该节点在 sink 上是否有 Cookie 快照（yes (<age>) / -），
可直接对应 `abw cookie-sources` 的 ID（即节点稳定 uid）。
DESCRIPTION 列是节点自述说明，可用于判断该节点的 Cookie 适合哪个站点/账号；
JSON 模式返回完整 description。
";

const COOKIE_SOURCES_HELP: &str = "\
abw cookie-sources — 查询 sink 上可用的 cookie source

用法:
  abw cookie-sources [--json]

选项:
  --json       输出 JSON envelope（ok/data/errors）
  -h, --help   显示本帮助

SOURCE_UID 列即节点稳定 uid（与 `abw nodes` 的 nodeUid 一致）；ABX_DEFAULT 只影响
未指定 --source 的 `abx sync/watch/inject` 与旧 session；abw 从不隐式使用默认 source。
UPDATED_AT 为快照文件的 mtime（Unix 秒）。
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

/// 当前受管 session 使用的远端 Cookie 来源。
#[derive(Debug, Clone, PartialEq, Eq)]
enum CookieChoice {
    /// 显式 `--state node:<source-uid>` 指定的一次性远端 source 快照。
    State(String),
    /// 显式 `--profile node:<source-uid>` 指定的持久托管 profile。
    Profile(String),
    /// 未指定节点选择器、显式 `--no-cookie-sync` 或环境变量禁用：不注入。
    Off,
}

#[allow(clippy::too_many_lines)]
fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    }
    if argv.first().map(String::as_str) == Some(abx::forwarder::INTERNAL_FORWARDER_CMD) {
        if argv.len() != 2 {
            eprintln!("abw: 内部转发器参数错误");
            return ExitCode::from(2);
        }
        return match abx::forwarder::run_forwarder_process(std::path::Path::new(&argv[1])) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("abw: session 转发器退出: {err:#}");
                ExitCode::from(1)
            }
        };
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
    if let Some(first) = argv.first().map(String::as_str) {
        match first {
            "skill" => return run_skill_command(&argv[1..]),
            "nodes" => return run_nodes_command(&argv[1..]),
            "cookie-sources" => return run_cookie_sources_command(&argv[1..]),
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
        eprint!("{USAGE}");
        return ExitCode::from(2);
    }
    let env_state_set = std::env::var_os("AGENT_BROWSER_STATE").is_some_and(|v| !v.is_empty());
    if let Err(err) = validate_env_state_conflicts(&parsed, env_state_set) {
        eprintln!("abw: {err}");
        return ExitCode::from(2);
    }
    // ABX_NO_COOKIE_SYNC 已失去作用：未指定节点选择器时本就不注入，指定时又以显式
    // 选择器为准。保留一次提示，避免旧配置让人误以为仍在生效。
    if std::env::var("ABX_NO_COOKIE_SYNC").is_ok_and(|value| is_truthy(&value)) {
        eprintln!(
            "abw: 提示：ABX_NO_COOKIE_SYNC 已不再影响行为（未指定 --state/--profile node:<uid> 时本来就不注入 Cookie）；如需关闭某个 session 的同步请用 --no-cookie-sync"
        );
    }
    let info_only = is_info_command(&parsed.pass);
    let close_command = !info_only && is_close_command(&parsed.pass);
    let loaded = if parsed.cdp_node.is_some() && !info_only && !close_command {
        load_node_client_config_lenient()
    } else {
        load_config_lenient()
    };
    let external_mode = parsed.cdp_node.is_some()
        || has_flag(&parsed.pass, FLAG_CDP)
        || has_flag(&parsed.pass, FLAG_AUTO_CONNECT);
    let explicit_state = env_state_set || has_flag(&parsed.pass, FLAG_STATE);
    // 原生 `--profile <name|path>` 属于本机 profile：既不解析节点来源，也要把
    // “本次不再由 abw 托管 Cookie”反映到注册表（Detach）。
    let native_profile = has_flag(&parsed.pass, FLAG_PROFILE);
    // 信息命令、外部目标、原生 state/profile 与 --no-cookie-sync 不解析 Cookie 来源；
    // 环境变量里的历史偏好不应破坏这些命令。
    let skip_cookie_selection = info_only
        || close_command
        || external_mode
        || explicit_state
        || native_profile
        || parsed.no_cookie_sync;
    if !skip_cookie_selection
        && std::env::var("ABX_COOKIE_SOURCE").is_ok_and(|value| !value.trim().is_empty())
    {
        eprintln!(
            "abw: ABX_COOKIE_SOURCE 已移除；请改用 `--state node:<source-uid>` 或 `--profile node:<source-uid>`（本机 Chrome profile 直接使用原生 --profile <name|path>）"
        );
        return ExitCode::from(2);
    }
    let choice = if skip_cookie_selection {
        if info_only || close_command || external_mode || explicit_state || native_profile {
            None
        } else {
            Some(CookieChoice::Off)
        }
    } else {
        match resolve_cookie_choice(&loaded, &parsed) {
            Ok(choice) => Some(choice),
            Err(err) => {
                eprintln!("abw: {err}");
                return ExitCode::from(2);
            }
        }
    };
    // 本次命令对 Cookie 归属的意图：注册表写入完全由它决定，而不是“argv 里有没有
    // --session”。普通命令（None）只在“已有条目且 session 已不活跃”时清理归属。
    let intent = if info_only || close_command {
        CookieIntent::None
    } else {
        match &choice {
            Some(CookieChoice::State(uid)) => {
                CookieIntent::Select { profile: false, uid: uid.clone() }
            }
            Some(CookieChoice::Profile(uid)) => {
                CookieIntent::Select { profile: true, uid: uid.clone() }
            }
            // 只有显式 `--no-cookie-sync` 才是 Disable；没有选择器时 `Off` 只是
            // “本次不注入”，不能把已有 session 的同步状态写成 false。
            Some(CookieChoice::Off) if parsed.no_cookie_sync => CookieIntent::Disable,
            None if external_mode => CookieIntent::Detach { external: true },
            None if explicit_state || native_profile => CookieIntent::Detach { external: false },
            Some(CookieChoice::Off) | None => CookieIntent::None,
        }
    };
    if parsed.strict_cookie_sync
        && !matches!(intent, CookieIntent::Select { .. })
        && !info_only
        && !close_command
    {
        eprintln!(
            "abw: 警告：--strict-cookie-sync 未指定 --state/--profile node:<uid>，本次没有可校验的 Cookie 准备步骤（已忽略）"
        );
    }
    if close_command && (parsed.state_node.is_some() || parsed.profile_node.is_some()) {
        eprintln!("abw: 提示：close 不使用 Cookie 选择器（--state/--profile node:<uid> 已忽略）");
    }
    let mut state_path = loaded.state_path().to_path_buf();
    let mut snapshot_options: Option<abx::sync::SyncOptions> = None;
    match &choice {
        Some(CookieChoice::State(source) | CookieChoice::Profile(source)) => {
            let options = match abx::cookie_sync::sync_options_for_source(
                &loaded,
                Some(source.as_str()),
                false,
            ) {
                Ok(options) => options,
                Err(err) => {
                    eprintln!("abw: {err:#}");
                    return ExitCode::from(2);
                }
            };
            state_path.clone_from(&options.state_path);
            snapshot_options = Some(options);
        }
        Some(CookieChoice::Off) | None => {}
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
    let state_path_text = state_path.to_string_lossy().into_owned();
    let env_session = std::env::var("AGENT_BROWSER_SESSION").ok();
    // 信息命令（skills get / session id / help）不参与 session-scope；环境变量里的
    // 历史值或非法值不应影响这些只读命令。
    let session_scope = if info_only {
        None
    } else {
        match resolve_session_scope(&parsed) {
            Ok(scope) => scope,
            Err(err) => {
                eprintln!("abw: {err}");
                return ExitCode::from(2);
            }
        }
    };
    let (auto_session, session_scope_fallback) = if let Some(scope) =
        session_scope.filter(|scope| *scope != SessionScope::Off)
        && !info_only
        && !has_session_flag(&parsed.pass)
        && resolve_session_name(&parsed.pass, env_session.as_deref()).is_none()
    {
        derive_scoped_session(&browser, scope)
    } else {
        (None, false)
    };
    let target_session = resolve_session_name(&parsed.pass, env_session.as_deref())
        .or_else(|| auto_session.clone())
        .unwrap_or_else(|| "default".to_string());
    let close_all = close_command && is_close_all_command(&parsed.pass);
    if !info_only && !close_command {
        if let Some(node) = parsed.cdp_node.clone() {
            match prepare_node_forward(&loaded, &node, &target_session, &mut parsed) {
                Ok(()) => {}
                Err(err) => {
                    eprintln!("abw: {err}");
                    return ExitCode::from(2);
                }
            }
        } else {
            // 同一 session 从 node:// 切回本机目标时，及时回收旧转发器，避免空转到空闲 TTL。
            if let Err(err) =
                abx::forwarder::stop_session_forwarder(&loaded.paths.cache_dir, &target_session)
            {
                eprintln!("abw: 警告：清理旧 session 转发器失败（忽略）: {err:#}");
            }
        }
    }
    let profile_tag = match &choice {
        Some(CookieChoice::Profile(source)) => Some(format!("node:{source}")),
        _ => None,
    };
    let profile_path = if let Some(uid) = match &choice {
        Some(CookieChoice::Profile(source)) => Some(source.as_str()),
        _ => None,
    } && !info_only
        && !close_command
    {
        match ensure_node_profile_dir(&loaded.paths, uid) {
            Ok(path) => Some(path.to_string_lossy().into_owned()),
            Err(err) => {
                eprintln!("abw: {err}");
                return ExitCode::from(1);
            }
        }
    } else {
        None
    };
    let disable_cookie_sync = matches!(choice, Some(CookieChoice::Off));
    let mut plan = make_plan(
        &parsed,
        &state_path_text,
        profile_path.as_deref(),
        auto_session.as_deref(),
        disable_cookie_sync,
    );
    // 归属校验与注册表写入都以「实际挂载的 session」为准：显式 --session / 环境变量 /
    // --session-scope 派生，缺省为 agent-browser 的 `default`。是否写表由 Cookie 意图
    // 决定，而不是 argv 里有没有 --session。
    let registry_store = RegistryStore::new(loaded.paths.registry_path());
    // 注册表只读一次：占用校验、元数据保留与写入共用同一份快照，避免多次读盘之间
    // 数据不一致。读失败时保留 None（只告警），由 profile 相关校验 fail-closed 兜底。
    let registry_snapshot = match registry_store.load() {
        Ok(registry) => Some(registry),
        Err(err) => {
            eprintln!("abw: 警告：读取 session 注册表失败: {err:#}");
            None
        }
    };
    let existing_entry =
        registry_snapshot.as_ref().and_then(|registry| registry.get(&target_session).cloned());
    // 已有归属（state/profile）或本次要写归属时都需要探测活跃状态：前者用于判断
    // “普通后续命令该保留还是清理”，后者用于禁止活跃 session 切换 Cookie 来源。
    let needs_active_probe = match &intent {
        // 选择来源时必须确认 session 是否已活跃（禁止活跃 session 换 source）。
        CookieIntent::Select { .. } => plan.inject_state || plan.bootstrap_profile,
        // Disable / 普通命令只有“已有归属”时才需要判断是保留还是清理；
        // Detach 只有在该 session 仍占用托管 profile 时才探测：切换目标前必须确认
        // 旧 Chrome 已退出，否则清空 profile 记录会让另一个 session 并发启动同一
        // user-data-dir。普通 external（无 profile）不需要额外探测。
        CookieIntent::Disable | CookieIntent::None => existing_entry.is_some(),
        CookieIntent::Detach { .. } => {
            existing_entry.as_ref().is_some_and(|entry| entry.profile.is_some())
        }
    };
    let active_sessions = if needs_active_probe { browser.list_sessions().ok() } else { None };
    let active_known = active_sessions.is_some();
    let session_active = active_sessions
        .as_ref()
        .is_some_and(|sessions| sessions.iter().any(|name| name == &target_session));
    // 托管 profile 仍然记在该 session 上时，不能直接切到外部目标/原生 profile：
    // 浏览器可能还在跑（或状态未知），先清空 profile 记录会让别的 session 并发启动
    // 同一 user-data-dir。要求先 close（或换新 session）。
    if matches!(intent, CookieIntent::Detach { .. })
        && let Some(profile) = existing_entry.as_ref().and_then(|entry| entry.profile.as_deref())
        && (session_active || !active_known)
    {
        let state = if session_active { "正在使用" } else { "可能仍在使用" };
        eprintln!(
            "abw: session `{target_session}` {state}托管 profile `{profile}`，不能直接切换浏览器目标；请先 close 或使用新的 --session"
        );
        return ExitCode::from(2);
    }
    if matches!(intent, CookieIntent::Select { .. }) {
        let action = check_session_ownership(
            &target_session,
            profile_tag.as_deref(),
            match &choice {
                Some(CookieChoice::State(uid) | CookieChoice::Profile(uid)) => Some(uid.as_str()),
                _ => None,
            },
            plan.inject_state,
            registry_snapshot.as_ref(),
            active_sessions.as_deref(),
        );
        match action {
            Ok(OwnershipAction::Proceed) => {
                if plan.inject_state && active_sessions.is_none() {
                    eprintln!(
                        "abw: 警告：无法确认 session `{target_session}` 是否活跃，仍将注入 --state（若它已在运行，当前页面可能被重置）"
                    );
                }
            }
            Ok(OwnershipAction::ReuseActiveProfile) => plan.bootstrap_profile = false,
            Ok(OwnershipAction::StripState) => {
                // 同一 session 已在运行时不要重复传 --state：agent-browser 会重置当前页面。
                plan.argv = strip_state_injection(&plan.argv, &state_path_text);
                plan.inject_state = false;
            }
            Err(message) => {
                eprintln!("abw: {message}");
                return ExitCode::from(2);
            }
        }
    }
    if plan.refresh_state
        && let Some(CookieChoice::State(source) | CookieChoice::Profile(source)) = &choice
    {
        match auto_pull_source(&loaded, source, parsed.strict_cookie_sync) {
            Ok(()) => {}
            Err(err) => {
                if parsed.strict_cookie_sync {
                    eprintln!("abw: 自动补拉 cookie 快照失败: {err}");
                    return ExitCode::from(1);
                }
                eprintln!("abw: 警告：自动补拉 cookie 快照失败（使用本地快照）: {err}");
            }
        }
    }
    let mut snapshot_ready = true;
    if plan.refresh_state
        && let Some(options) = &snapshot_options
    {
        let source = match &choice {
            Some(CookieChoice::State(source) | CookieChoice::Profile(source)) => source.as_str(),
            _ => "（未指定）",
        };
        match abx::sync::sync(options) {
            Ok(outcome) => {
                if !outcome.sidecar_exists {
                    snapshot_ready = false;
                    let message = format!(
                        "cookie source `{source}` 尚无快照（{} 不存在）",
                        options.sidecar_db.display()
                    );
                    if matches!(choice, Some(CookieChoice::State(_))) || parsed.strict_cookie_sync {
                        eprintln!("abw: {message}");
                        return ExitCode::from(1);
                    }
                    eprintln!("abw: 警告：{message}；使用本地 profile 继续");
                }
            }
            Err(err) => {
                snapshot_ready = false;
                if parsed.strict_cookie_sync {
                    eprintln!("abw: 刷新 cookie state 失败: {err:#}");
                    return ExitCode::from(1);
                }
                eprintln!("abw: 警告：刷新 cookie state 失败（继续启动）: {err:#}");
            }
        }
    }
    if plan.inject_state && !state_path.exists() {
        plan.argv = strip_state_injection(&plan.argv, &state_path_text);
        plan.inject_state = false;
        eprintln!(
            "abw: 警告：state 文件不存在（{}），本次不注入 --state；请检查 --state node:<source-uid> 或先运行 `abx sync`",
            state_path.display()
        );
    }
    if plan.bootstrap_profile
        && let Some(profile_path) = plan.profile_path.as_deref()
    {
        let state_ready = snapshot_ready && state_path.exists();
        if state_ready {
            let bootstrap_argv = build_profile_bootstrap_argv(&plan.argv, &state_path_text);
            if let Err(err) = browser.run_quiet(&bootstrap_argv, PROFILE_BOOTSTRAP_TIMEOUT) {
                if parsed.strict_cookie_sync {
                    eprintln!("abw: profile `{profile_path}` Cookie 初始化失败: {err:#}");
                    return ExitCode::from(1);
                }
                eprintln!(
                    "abw: 警告：profile `{profile_path}` Cookie 初始化失败（继续执行原命令）: {err:#}"
                );
            }
        } else if snapshot_ready {
            eprintln!(
                "abw: 警告：state 文件不存在（{}），跳过 profile Cookie 初始化",
                state_path.display()
            );
        }
    }
    if !plan.info_only && !close_command {
        let meta = effective_registry_meta(
            &intent,
            profile_tag.as_deref(),
            existing_entry.as_ref(),
            session_active,
            active_known,
        );
        if let Some(meta) = meta {
            update_registry(
                &loaded,
                &target_session,
                &meta,
                session_scope_fallback
                    || existing_entry.as_ref().is_some_and(|entry| entry.session_scope_fallback),
                !session_scope_fallback,
            );
        }
        // 顶层回退标记与是否写 session 条目无关：只要本次发生了 scope 推导失败回退，
        // 就记录下来，watcher 才能知道默认 session 可能被未隔离的命令污染。
        if session_scope_fallback {
            mark_scope_fallback(&loaded, session_scope.map_or("unknown", SessionScope::as_str));
        }
    }
    let cleanup_close_forwarders = || {
        let cleanup = if close_all {
            abx::forwarder::stop_all_forwarders(&loaded.paths.cache_dir).map(|_| ())
        } else {
            abx::forwarder::stop_session_forwarder(&loaded.paths.cache_dir, &target_session)
                .map(|_| ())
        };
        if let Err(err) = cleanup {
            eprintln!("abw: 警告：清理 session 转发器失败（忽略）: {err:#}");
        }
    };
    // close 前先停转发器：即使 agent-browser close 挂起/失败，端口也已被回收。
    if close_command {
        cleanup_close_forwarders();
    }
    let code = run_browser(&browser, &plan);
    if close_command {
        cleanup_close_forwarders();
    }
    code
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

fn fallback_loaded_config() -> LoadedConfig {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    LoadedConfig {
        config: abx_core::config::Config::default(),
        paths: Paths::resolve(&home, |_| None),
        rules: abx_core::config::DomainRules::default(),
        max_cookies: abx_core::config::DEFAULT_COOKIE_MAX,
    }
}

fn load_config_lenient() -> LoadedConfig {
    match abx::config::load() {
        Ok(loaded) => loaded,
        Err(err) => {
            eprintln!("abw: 警告：配置加载失败（{err:#}），使用默认配置");
            fallback_loaded_config()
        }
    }
}

/// `abw nodes` / `abw --cdp node://...` 使用的配置加载：必要时先补齐旧版 hub 的客户端身份。
fn load_node_client_config_lenient() -> LoadedConfig {
    match abx::config::load_for_node_client() {
        Ok(loaded) => loaded,
        Err(err) => {
            eprintln!("abw: 警告：配置加载失败（{err:#}），使用默认配置");
            fallback_loaded_config()
        }
    }
}

/// `ListChrome` 探测结果：是否找到可连接目标、目标 uid 与 Chrome WS path。
#[derive(Debug, Clone, Default)]
struct NodeChromeProbe {
    found: bool,
    node_uid: Option<String>,
    chrome_ws_path: Option<String>,
}

/// 通过现有 `ListChrome` 探测拿到目标节点 uid 与 `DevToolsActivePort` 中的浏览器级
/// WebSocket 路径。查询失败、旧节点未返回路径或节点不在线/不允许访问时，分别保留
/// 可识别的 `found` 与可选字段供转发器复用/降级决策。
fn probe_node_chrome(
    uplink: &abx::node_client::ClientUplink,
    node_selector: &str,
    target_port: u16,
) -> NodeChromeProbe {
    if uplink.token.trim().is_empty() || uplink.node_key.trim().is_empty() {
        return NodeChromeProbe::default();
    }
    let Ok(socket) = resolve_hub_socket(&uplink.name, &uplink.address) else {
        return NodeChromeProbe::default();
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return NodeChromeProbe::default();
    };
    let Some(nodes) = runtime.block_on(async {
        let query = abx::tunnel::list_chrome_nodes(
            socket,
            &uplink.token,
            &uplink.source_node,
            &uplink.node_key,
        );
        tokio::time::timeout(std::time::Duration::from_secs(2), query).await.ok()?.ok()
    }) else {
        return NodeChromeProbe::default();
    };
    let Some(node) = nodes.into_iter().find(|node| {
        node.online
            && node.allowed
            && node.chrome_listening
            && node.chrome_port == target_port
            && (node.node_id == node_selector || node.node_uid == node_selector)
    }) else {
        return NodeChromeProbe::default();
    };
    let node_uid = {
        let uid = node.node_uid.trim();
        if uid.is_empty() { None } else { Some(uid.to_string()) }
    };
    NodeChromeProbe { found: true, node_uid, chrome_ws_path: node.chrome_ws_path }
}

/// 为 `--cdp node://...` 查找/创建 session 级常驻本地转发器，并把参数改写成指向稳定本地端点的 `--cdp`。
fn prepare_node_forward(
    loaded: &LoadedConfig,
    node: &abx_core::wrapper::NodeSpec,
    session: &str,
    parsed: &mut WrapperArgs,
) -> Result<(), String> {
    let uplinks = abx::node_client::resolve_uplinks(&loaded.config.node)?;
    let uplink = if let Some(selector) = node.hub.as_deref() {
        let matched: Vec<_> = uplinks
            .iter()
            .filter(|uplink| {
                uplink.uid == selector || uplink.name == selector || uplink.address == selector
            })
            .collect();
        match matched.as_slice() {
            [only] => *only,
            [] => {
                return Err(format!(
                    "未找到 hub `{selector}`（可用 abx node hub list 查看 uid/名称/地址；--cdp node://<hub>/<node>[:port]）"
                ));
            }
            many => {
                let list: Vec<String> =
                    many.iter().map(|uplink| format!("{} ({})", uplink.name, uplink.uid)).collect();
                return Err(format!(
                    "hub 选择器 `{selector}` 匹配到多个 hub（{}），请改用 uid 或地址",
                    list.join(", ")
                ));
            }
        }
    } else {
        match uplinks.as_slice() {
            [] => {
                return Err(
                    "使用 --cdp node://... 需要先添加 hub（abx node hub add <host[:port]>）"
                        .to_string(),
                );
            }
            [only] => only,
            many => {
                let names: Vec<String> =
                    many.iter().map(|uplink| format!("{} ({})", uplink.name, uplink.uid)).collect();
                return Err(format!(
                    "配置了多个 hub（{}），请用 --cdp node://<hub>/{} 指定（可用 uid 或地址消歧）",
                    names.join(", "),
                    node.node_id
                ));
            }
        }
    };
    if uplink.token.trim().is_empty() {
        return Err(format!(
            "使用 --cdp node://... 需要 hub `{}` 已完成审批并获取 token（等待 hub 管理员执行 abx hub approve）",
            uplink.name
        ));
    }
    let target_port = node.port_or(loaded.config.remote.port);
    if target_port == 0 {
        return Err("目标端口不能为 0（检查 --cdp node://<id>[:port] 与 remote.port）".to_string());
    }
    let probe = probe_node_chrome(uplink, &node.node_id, target_port);
    let target_node = probe.node_uid.clone().unwrap_or_else(|| node.node_id.clone());
    let request = abx::forwarder::ForwarderRequest {
        session: session.to_string(),
        hub_uid: uplink.uid.clone(),
        hub_name: uplink.name.clone(),
        node_uid: probe.node_uid,
        node_selector: node.node_id.clone(),
        target_node,
        target_port,
        chrome_ws_path: probe.chrome_ws_path,
        probe_known: probe.found,
    };
    let metadata = abx::forwarder::ensure_forwarder(&loaded.paths.cache_dir, &request)
        .map_err(|err| format!("准备 session 转发器失败: {err:#}"))?;
    let endpoint = if let Some(path) = metadata.chrome_ws_path {
        eprintln!(
            "abw: 通过节点 `{}` 的 Chrome DevTools WebSocket 端点连接（session `{session}` 复用本地端口 {}；如目标 Chrome 弹出远程调试授权框请点击“允许”）",
            node.node_id, metadata.port
        );
        format!("ws://127.0.0.1:{}{}", metadata.port, path)
    } else {
        metadata.port.to_string()
    };
    // 注入本地端点；不追加 --pin-tab，是否固定 tab 完全由用户决定。
    parsed.pass.insert(0, endpoint);
    parsed.pass.insert(0, "--cdp".to_string());
    parsed.cdp_node = None;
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
        "未知的 cookie source `{source}`（`--state node:<source-uid>` / `--profile node:<source-uid>`）；可用 source: {}；默认 source: {default} 仅影响未指定 --source 的 abx sync/watch/inject（可用 `abw cookie-sources` 查看）",
        if available.is_empty() { "（无）".to_string() } else { available.join(", ") }
    ))
}

/// 确认（必要时创建）托管 profile 目录并返回其绝对路径（已 canonicalize）。
///
/// 托管 profile 会承载 Chrome 登录态数据，因此：
/// - 只接受真实目录，拒绝符号链接（创建前后各校验一次，避免检查-使用之间被替换）；
/// - 权限只收紧不放宽：已是 `0700` 时不再改写，组/其他用户可访问时才收紧；
/// - 最终路径必须仍落在 `<data_dir>/profiles/node/<uid>` 之下。
fn ensure_node_profile_dir(paths: &Paths, uid: &str) -> Result<PathBuf, String> {
    if !is_valid_source_uid(uid) {
        return Err(format!("无效的 source uid `{uid}`，不能创建托管 profile"));
    }
    let root = paths.node_profiles_dir();
    let dir = root.join(uid);
    for path in [&root, &dir] {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "托管 profile 路径 `{}` 是符号链接，拒绝使用",
                        path.display()
                    ));
                }
                if !meta.is_dir() {
                    return Err(format!("托管 profile 路径 `{}` 不是目录", path.display()));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(path).map_err(|err| {
                    format!("创建托管 profile 目录 `{}` 失败: {err}", path.display())
                })?;
            }
            Err(err) => {
                return Err(format!("检查托管 profile 目录 `{}` 失败: {err}", path.display()));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let mode = std::fs::symlink_metadata(path)
                .map_err(|err| format!("检查托管 profile 目录 `{}` 失败: {err}", path.display()))?
                .permissions()
                .mode()
                & 0o777;
            if mode & 0o077 != 0 {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(
                    |err| format!("设置托管 profile 目录 `{}` 权限失败: {err}", path.display()),
                )?;
            }
        }
    }
    let canonical_root = std::fs::canonicalize(&root)
        .map_err(|err| format!("解析托管 profile 根目录 `{}` 失败: {err}", root.display()))?;
    let canonical = std::fs::canonicalize(&dir)
        .map_err(|err| format!("解析托管 profile 路径 `{}` 失败: {err}", dir.display()))?;
    if canonical.parent() != Some(canonical_root.as_path()) {
        return Err(format!(
            "托管 profile 路径 `{}` 不在 `{}` 之下，拒绝使用",
            canonical.display(),
            canonical_root.display()
        ));
    }
    Ok(canonical)
}

/// `abw nodes` 的解析结果。
#[derive(Debug, Default, PartialEq, Eq)]
struct NodesQuery {
    hub: Option<String>,
    all: bool,
    json: bool,
}

enum ParsedQuery<T> {
    Run(T),
    Help,
}

fn parse_nodes_query(args: &[String]) -> Result<ParsedQuery<NodesQuery>, String> {
    let mut query = NodesQuery::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(ParsedQuery::Help),
            "--all" => query.all = true,
            "--json" => query.json = true,
            "--hub" => {
                let Some(value) = args.get(i + 1) else {
                    return Err("--hub 缺少取值".to_string());
                };
                if value.starts_with('-') {
                    return Err(format!("--hub 缺少取值：{value}"));
                }
                if !is_valid_hub_selector(value) {
                    return Err(format!(
                        "无效的 --hub 取值 `{value}`（需要已配置的 hub 名称或地址）"
                    ));
                }
                query.hub = Some(value.clone());
                i += 2;
                continue;
            }
            other if other.starts_with("--hub=") => {
                let value = &other["--hub=".len()..];
                if !is_valid_hub_selector(value) {
                    return Err(format!(
                        "无效的 --hub 取值 `{value}`（需要已配置的 hub 名称或地址）"
                    ));
                }
                query.hub = Some(value.to_string());
            }
            other if other.starts_with('-') => {
                return Err(format!("未知选项 `{other}`"));
            }
            other => {
                return Err(format!("不接受额外参数 `{other}`"));
            }
        }
        i += 1;
    }
    Ok(ParsedQuery::Run(query))
}

fn parse_cookie_sources_query(args: &[String]) -> Result<ParsedQuery<bool>, String> {
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(ParsedQuery::Help),
            "--json" => json = true,
            other => return Err(format!("不接受参数 `{other}`（仅支持 --json）")),
        }
    }
    Ok(ParsedQuery::Run(json))
}

/// 把秒数裁成 `12s` / `3m` / `5h` / `2d`，用于 COOKIE 列的“多久前同步”。
fn format_age(secs: i64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3_600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

/// 人读表格中的说明列：按字符截断，避免一行过长；JSON 始终返回完整文本。
fn truncate_description(value: &str, max_chars: usize) -> String {
    let trimmed = value.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// `--json` 模式下错误也要输出 envelope：脚本不应在 stdout 上拿到空内容。
fn nodes_error_envelope(message: &str) -> serde_json::Value {
    serde_json::json!({
        "ok": false,
        "data": { "nodes": [] },
        "errors": [{ "hub": null, "error": message }],
    })
}

fn sources_error_envelope(default: Option<&str>, message: &str) -> serde_json::Value {
    serde_json::json!({
        "ok": false,
        "data": { "default": default, "sources": [] },
        "errors": [{ "error": message }],
    })
}

fn run_nodes_command(args: &[String]) -> ExitCode {
    let json_requested = args.iter().any(|arg| arg == "--json");
    match parse_nodes_query(args) {
        Ok(ParsedQuery::Help) => {
            print!("{NODES_HELP}");
            ExitCode::SUCCESS
        }
        Ok(ParsedQuery::Run(query)) => {
            let loaded = load_node_client_config_lenient();
            run_list_nodes(&loaded, &query)
        }
        Err(err) => {
            if json_requested {
                println!("{}", nodes_error_envelope(&err));
            } else {
                eprintln!("abw nodes: {err}");
            }
            ExitCode::from(2)
        }
    }
}

fn run_cookie_sources_command(args: &[String]) -> ExitCode {
    let json_requested = args.iter().any(|arg| arg == "--json");
    match parse_cookie_sources_query(args) {
        Ok(ParsedQuery::Help) => {
            print!("{COOKIE_SOURCES_HELP}");
            ExitCode::SUCCESS
        }
        Ok(ParsedQuery::Run(json)) => {
            let loaded = load_config_lenient();
            run_list_cookie_sources(&loaded, json)
        }
        Err(err) => {
            if json_requested {
                println!("{}", sources_error_envelope(None, &err));
            } else {
                eprintln!("abw cookie-sources: {err}");
            }
            ExitCode::from(2)
        }
    }
}

fn resolve_hub_socket(name: &str, address: &str) -> Result<std::net::SocketAddr, String> {
    let hp = abx_core::parse_host_port(address)
        .map_err(|err| format!("hub `{name}` 地址非法 `{address}`: {err}"))?;
    let host = hp.host.clone();
    let port = hp.port;
    let address_owned = address.to_string();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let resolved = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|err| format!("解析 hub 地址 `{address_owned}` 失败: {err}"))
            .and_then(|mut addrs| {
                addrs.next().ok_or_else(|| format!("解析 hub 地址 `{address_owned}` 未得到结果"))
            });
        let _ = tx.send(resolved);
    });
    match rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(Ok(addr)) => Ok(addr),
        Ok(Err(err)) => Err(format!("hub `{name}` {err}")),
        Err(_) => Err(format!("解析 hub `{name}` 地址 `{address}` 超时（3s）")),
    }
}

#[allow(clippy::too_many_lines)]
fn run_list_nodes(loaded: &LoadedConfig, query: &NodesQuery) -> ExitCode {
    let uplinks = match abx::node_client::resolve_uplinks(&loaded.config.node) {
        Ok(uplinks) => uplinks,
        Err(err) => {
            if query.json {
                println!("{}", nodes_error_envelope(&err));
            } else {
                eprintln!("abw: {err}");
            }
            return ExitCode::from(2);
        }
    };
    let selected: Vec<&abx::node_client::ClientUplink> =
        if let Some(selector) = query.hub.as_deref() {
            let matched: Vec<_> = uplinks
                .iter()
                .filter(|uplink| {
                    uplink.uid == selector || uplink.name == selector || uplink.address == selector
                })
                .collect();
            if matched.is_empty() {
                let message =
                    format!("未找到 hub `{selector}`（可用 `abx node hub list` 查看已配置 hub）");
                if query.json {
                    println!("{}", nodes_error_envelope(&message));
                } else {
                    eprintln!("abw: {message}");
                }
                return ExitCode::from(2);
            }
            matched
        } else {
            uplinks.iter().collect()
        };
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(err) => {
            let message = format!("初始化运行时失败: {err}");
            if query.json {
                println!("{}", nodes_error_envelope(&message));
            } else {
                eprintln!("abw: {message}");
            }
            return ExitCode::from(1);
        }
    };
    // COOKIE 列：该节点 uid 在 sink 上是否有 cookie 快照（即能否用于 `--state node:<uid>`）。
    let source_updates: std::collections::HashMap<String, i64> =
        match abx::cookie_sync::try_collect_source_statuses(loaded, &abx::system::RealSystem) {
            Ok(statuses) => statuses
                .into_iter()
                .filter_map(|status| status.updated_at.map(|ts| (status.id, ts)))
                .collect(),
            Err(err) => {
                // 不让整张节点表因为本地 source 目录不可读而失败，但必须明确告知
                // COOKIE 列不可信，否则会与 `abw cookie-sources` 的退出码矛盾。
                eprintln!("abw: 警告：无法读取 cookie source 状态（COOKIE 列不可用）: {err}");
                std::collections::HashMap::new()
            }
        };
    let now = abx::sync::unix_now();
    let mut entries: Vec<serde_json::Value> = Vec::new();
    let mut errors: Vec<serde_json::Value> = Vec::new();
    let mut any_ok = false;
    for uplink in selected {
        if uplink.token.trim().is_empty() {
            errors.push(serde_json::json!({
                "hub": uplink.name,
                "error": "尚未获取 hub token（等待 hub 管理员执行 abx hub approve）",
            }));
            continue;
        }
        let socket = match resolve_hub_socket(&uplink.name, &uplink.address) {
            Ok(socket) => socket,
            Err(err) => {
                errors.push(serde_json::json!({ "hub": uplink.name, "error": err }));
                continue;
            }
        };
        match runtime.block_on(abx::tunnel::list_chrome_nodes(
            socket,
            &uplink.token,
            &uplink.source_node,
            &uplink.node_key,
        )) {
            Ok(nodes) => {
                any_ok = true;
                for node in nodes {
                    if !(query.all || (node.online && node.allowed)) {
                        continue;
                    }
                    let cookie_updated_at = source_updates.get(node.node_uid.as_str()).copied();
                    entries.push(serde_json::json!({
                        "hub": uplink.name,
                        "hubUid": uplink.uid,
                        "nodeId": node.node_id,
                        "nodeUid": node.node_uid,
                        "description": node.description,
                        "online": node.online,
                        "allowed": node.allowed,
                        "chromePort": node.chrome_port,
                        "chromeListening": node.chrome_listening,
                        "chromeWsPath": node.chrome_ws_path,
                        "cookieUpdatedAt": cookie_updated_at,
                        "message": node.message,
                    }));
                }
            }
            Err(err) => errors.push(serde_json::json!({
                "hub": uplink.name,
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
    if query.json {
        let envelope = serde_json::json!({
            "ok": ok,
            "data": { "nodes": entries },
            "errors": errors,
        });
        println!("{envelope}");
    } else {
        if entries.is_empty() {
            if query.all {
                println!("没有可查询的节点（仅显示已批准节点）");
            } else {
                println!("没有可连接的节点 Chrome（使用 --all 查看离线或被拒绝的节点）");
            }
        } else {
            println!(
                "HUB              NODE               ONLINE  ALLOWED  CHROME           COOKIE       DESCRIPTION                              MESSAGE"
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
                let cookie =
                    entry.get("cookieUpdatedAt").and_then(serde_json::Value::as_i64).map_or_else(
                        || "-".to_string(),
                        |ts| format!("yes ({})", format_age(now.saturating_sub(ts))),
                    );
                let message =
                    entry.get("message").and_then(serde_json::Value::as_str).unwrap_or("");
                let description =
                    entry.get("description").and_then(serde_json::Value::as_str).unwrap_or("");
                println!(
                    "{:<16} {:<18} {:<7} {:<8} {:<16} {:<12} {:<40} {}",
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
                    cookie,
                    if description.trim().is_empty() {
                        "-".to_string()
                    } else {
                        truncate_description(description, 40)
                    },
                    message,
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

fn run_list_cookie_sources(loaded: &LoadedConfig, json: bool) -> ExitCode {
    let default = abx::cookie_sync::default_source(loaded);
    let statuses =
        match abx::cookie_sync::try_collect_source_statuses(loaded, &abx::system::RealSystem) {
            Ok(statuses) => statuses,
            Err(err) => {
                if json {
                    println!("{}", sources_error_envelope(default.as_deref(), &err));
                } else {
                    eprintln!("abw: {err}");
                }
                return ExitCode::from(1);
            }
        };
    if json {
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
    println!("SOURCE_UID           ABX_DEFAULT  UPDATED_AT  SNAPSHOT_AT  COOKIES  SIDECAR");
    for status in &statuses {
        println!(
            "{:<20} {:<12} {:<11} {:<12} {:<8} {}",
            status.id,
            if status.default { "yes" } else { "no" },
            status.updated_at.map_or_else(|| "-".to_string(), |ts| ts.to_string()),
            status.snapshot_at.map_or_else(|| "-".to_string(), |ts| ts.to_string()),
            status.cookies.map_or_else(|| "-".to_string(), |n| n.to_string()),
            status.sidecar_db.display(),
        );
    }
    println!("默认 source: {}", default.as_deref().unwrap_or("（无）"));
    println!("注：ABX_DEFAULT 只影响未指定 --source 的 abx sync/watch/inject，abw 不会隐式使用。");
    ExitCode::SUCCESS
}

fn local_node_id(loaded: &LoadedConfig) -> Option<&str> {
    loaded.config.node.id.as_deref().map(str::trim).filter(|value| !value.is_empty())
}

fn resolve_cookie_choice(
    loaded: &LoadedConfig,
    parsed: &WrapperArgs,
) -> Result<CookieChoice, String> {
    if parsed.no_cookie_sync {
        return Ok(CookieChoice::Off);
    }
    let (id, is_profile) = if let Some(id) = &parsed.state_node {
        (id, false)
    } else if let Some(id) = &parsed.profile_node {
        (id, true)
    } else {
        return Ok(CookieChoice::Off);
    };
    if local_node_id(loaded) == Some(id.as_str()) {
        return Err(format!(
            "本机节点 `{id}` 不能作为 --state node:<source-uid> / --profile node:<source-uid>；本机 Chrome 登录态请使用原生 --profile <name|path> 或 --cdp/--auto-connect"
        ));
    }
    validate_available_cookie_source(loaded, id)?;
    Ok(if is_profile { CookieChoice::Profile(id.clone()) } else { CookieChoice::State(id.clone()) })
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

fn mark_scope_fallback(loaded: &LoadedConfig, scope: &str) {
    let store = RegistryStore::new(loaded.paths.registry_path());
    let now = u64::try_from(abx::sync::unix_now()).unwrap_or(0);
    if let Err(err) = store.update(|registry| {
        registry.mark_scope_fallback(scope, now);
        Ok(())
    }) {
        eprintln!("abw: 警告：写入 sessionScopeFallback 标记失败: {err:#}");
    }
}

fn derive_scoped_session(browser: &AgentBrowser, scope: SessionScope) -> (Option<String>, bool) {
    let scope_name = scope.as_str();
    let prefix = scope.session_prefix();
    match browser.run_output_with_timeout(
        &["session", "id", "--scope", scope_name, "--prefix", &prefix],
        SESSION_ID_DERIVE_TIMEOUT,
    ) {
        Ok(output) => {
            let id = output.trim();
            if is_valid_scoped_session_id(id) {
                (Some(id.to_string()), false)
            } else {
                eprintln!(
                    "abw: 警告：agent-browser 返回的 session id 非法（{id:?}），本次回退到默认 session（未做隔离）"
                );
                (None, true)
            }
        }
        Err(err) => {
            eprintln!(
                "abw: 警告：无法生成 {scope_name} session id（本次回退到默认 session，未做隔离）: {err:#}"
            );
            (None, true)
        }
    }
}

/// 推导 session id 的等待上限（agent-browser 挂起时不阻塞 abw 启动）。
const SESSION_ID_DERIVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// profile bootstrap（`state load` 预启动）的等待上限：需要拉起 Chrome 并加载 Cookie，
/// 比只读查询宽松，但仍必须有上限，避免 daemon 卡住时 `abw` 永久挂起。
const PROFILE_BOOTSTRAP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// agent-browser 推导出的 session id 校验：允许 `.`（域/路径样式）与大小写，
/// 仅要求非空、限长、ASCII 安全字符且不能以 `-`/`.` 开头（避免被当作选项或路径）。
fn is_valid_scoped_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('-')
        && id != "."
        && id != ".."
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// 按 TTL 自动补拉 source 快照；未过期时不做任何网络请求。
fn auto_pull_source(loaded: &LoadedConfig, source_uid: &str, strict: bool) -> Result<(), String> {
    let max_age = abx::cookie_pull::max_age_secs_from_env();
    if loaded.config.node.hubs.is_empty()
        && loaded.config.node.role != Some(abx_core::NodeRole::Hub)
    {
        // 普通 node 没有任何 hub 时不存在可补拉的远端 source；保持纯离线行为。
        // hub 角色使用 self-uplink，不依赖 [[node.hubs]]。
        return Ok(());
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("初始化补拉运行时失败: {err}"))?;
    // refresh_if_stale 内部会再判断一次 TTL，未过期时直接返回 None，不发起网络请求。
    let result = runtime.block_on(async {
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            abx::cookie_pull::refresh_if_stale(loaded, source_uid, max_age),
        )
        .await
    });
    match result {
        Ok(Ok(Some(report))) => {
            eprintln!(
                "abw: 已自动补拉 source `{}`（{} 条，经由 hub `{}`）",
                report.source_uid, report.cookies, report.hub
            );
            Ok(())
        }
        Ok(Ok(None)) => Ok(()),
        Ok(Err(err)) => Err(format!("{err:#}")),
        Err(_) => {
            if strict {
                Err("自动补拉超时（3s）".to_string())
            } else {
                Err("自动补拉超时（3s），继续使用本地快照".to_string())
            }
        }
    }
}

fn make_plan(
    parsed: &WrapperArgs,
    state_path: &str,
    profile_path: Option<&str>,
    auto_session: Option<&str>,
    disable_cookie_sync: bool,
) -> Plan {
    let env_state_set = std::env::var_os("AGENT_BROWSER_STATE").is_some_and(|v| !v.is_empty());
    let env_session = std::env::var("AGENT_BROWSER_SESSION").ok();
    let input = PlanInput {
        args: parsed,
        disable_cookie_sync,
        env_state_set,
        env_session: env_session.as_deref(),
        auto_session,
        state_path,
        profile_path,
    };
    build_plan(&input)
}

/// 托管 profile / 已运行 session 的归属校验结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnershipAction {
    /// 正常继续（必要时执行 bootstrap）。
    Proceed,
    /// session 已活跃且 profile 一致：复用，不重复 bootstrap。
    ReuseActiveProfile,
    /// session 已活跃且是 `--state` 模式：不要重复注入 `--state`（会重置当前页面）。
    StripState,
}

/// 启动前校验 session 与托管 profile / Cookie 来源的归属关系。
///
/// # Errors
///
/// - profile 模式在「活跃状态未知」或「注册表不可读」时 fail-closed：无法证明没有其他
///   进程正在使用同一 profile 目录，而 Chrome 对同一 user-data-dir 的并发启动会直接失败
///   甚至损坏 profile；
/// - `--state` 模式在活跃（或活跃状态未知）且注册表记录的 `cookieSource` 与本次不同时
///   拒绝，避免同一浏览器里混用两个 source 的 Cookie；活跃但注册表没有来源记录
///   （`--cdp` / 原生 profile / 旧版本启动）同样拒绝，因为无法证明“同源”。
fn check_session_ownership(
    session: &str,
    profile_tag: Option<&str>,
    cookie_source: Option<&str>,
    inject_state: bool,
    registry: Option<&Registry>,
    active_sessions: Option<&[String]>,
) -> Result<OwnershipAction, String> {
    let existing = registry.and_then(|registry| registry.get(session));
    let recorded_source = existing.and_then(|entry| entry.cookie_source.as_deref());
    let active = active_sessions.map(|list| list.iter().any(|name| name == session));
    match active {
        // 探测失败：profile 模式无法确认占用，必须 fail-closed。
        None if profile_tag.is_some() => Err(
            "无法确认 session 活跃状态（agent-browser session list 失败）；为避免托管 profile 被并发复用已中止，可重试或改用 --state node:<source-uid>"
                .to_string(),
        ),
        // state 模式探测失败时，只有“换来源”这一种情况需要 fail-closed：无法证明
        // 该 session 没有在使用另一个 source 的登录态。
        None if inject_state => {
            if let (Some(expected), Some(owner)) = (cookie_source, recorded_source)
                && owner != expected
            {
                return Err(format!(
                    "无法确认 session `{session}` 活跃状态（agent-browser session list 失败），且注册表记录其 Cookie 来源为 node:{owner}；为避免混用来源已中止，请重试或先 close"
                ));
            }
            Ok(OwnershipAction::Proceed)
        }
        // 非 profile / 非 state 模式保持旧降级行为。
        None => Ok(OwnershipAction::Proceed),
        Some(true) => {
            if let Some(expected) = profile_tag {
                return match existing.and_then(|entry| entry.profile.as_deref()) {
                    Some(owner) if owner == expected => Ok(OwnershipAction::ReuseActiveProfile),
                    _ => Err(format!(
                        "session `{session}` 已在运行，但不是以托管 profile `{expected}` 启动；请先 close 或使用新的 --session"
                    )),
                };
            }
            if let Some(owner) = existing.and_then(|entry| entry.profile.as_deref())
                && inject_state
            {
                return Err(format!(
                    "session `{session}` 已在运行且使用托管 profile `{owner}`；请继续使用 --profile 或先 close"
                ));
            }
            if inject_state {
                match (cookie_source, recorded_source) {
                    // 只有能证明“来源相同”才允许继续（并剥离重复注入）。
                    (Some(expected), Some(owner)) if owner == expected => {
                        return Ok(OwnershipAction::StripState);
                    }
                    (Some(expected), Some(owner)) => {
                        return Err(format!(
                            "session `{session}` 已在运行且 Cookie 来源为 node:{owner}，不能切换为 node:{expected}；请先 close 或使用新的 --session"
                        ));
                    }
                    // 来源未知（`--cdp` / 原生 --profile / 旧版本启动，或注册表无条目）：
                    // 无法证明没有混用，不能把新 source 记到该活跃 session 上——否则 watcher
                    // 会按新来源续注，正好造成跨来源混用。
                    (Some(expected), None) => {
                        return Err(format!(
                            "session `{session}` 已在运行，但注册表未记录其 Cookie 来源（可能由 --cdp / 原生 --profile / 旧版本启动）；为避免把它与 node:{expected} 的登录态混用已中止，请先 close 或使用新的 --session"
                        ));
                    }
                    _ => return Ok(OwnershipAction::Proceed),
                }
            }
            Ok(OwnershipAction::Proceed)
        }
        Some(false) => {
            let Some(expected) = profile_tag else {
                return Ok(OwnershipAction::Proceed);
            };
            let registry = registry.ok_or_else(|| {
                "读取 session 注册表失败，无法确认托管 profile 是否已被其他 session 占用".to_string()
            })?;
            let active = active_sessions.unwrap_or_default();
            for (name, entry) in registry.entries() {
                if name != session
                    && entry.profile.as_deref() == Some(expected)
                    && active.iter().any(|active_name| active_name == name)
                {
                    return Err(format!(
                        "profile `{expected}` 已被活跃 session `{name}` 占用；请复用该 session 或改用 --state node:<source-uid>"
                    ));
                }
            }
            Ok(OwnershipAction::Proceed)
        }
    }
}

/// 本次命令对 Cookie 归属的意图。
#[derive(Debug, Clone, PartialEq, Eq)]
enum CookieIntent {
    /// 显式 `--state node:<uid>` / `--profile node:<uid>`。
    Select { profile: bool, uid: String },
    /// 显式 `--no-cookie-sync`：关闭该 session 的同步，但保留已有归属。
    Disable,
    /// 本次命令把浏览器从托管 Cookie 上摘下来：原生 `--profile` / `--state`（managed）
    /// 或 `--cdp`（含 node://）/ `--auto-connect`（external）。
    Detach { external: bool },
    /// 普通命令：不改写已有归属（除非 session 已不活跃）。
    None,
}

/// 一次启动要写进注册表的最终归属元数据。
struct RegistryMeta<'a> {
    kind: SessionKind,
    cookie_sync: bool,
    cookie_source: Option<&'a str>,
    profile: Option<&'a str>,
}

/// 计算本次命令应写入注册表的元数据；`None` 表示不写。
///
/// 写入策略由 [`CookieIntent`] 决定，而不是“argv 里有没有 `--session`”：
///
/// - `Select`：显式选择优先，`cookieSync` 一定回到 true（因此 `--no-cookie-sync` 可逆）；
/// - `Disable`：置 false，但保留已有 `cookieSource` / `profile` 归属；
/// - `Detach`：清空归属，按外部目标或本机 profile 记为 external / disabled；
/// - `None`：普通命令不改写；只有“已有条目且确认 session 已不活跃”时才清理，
///   因为此时浏览器是被本次命令重新拉起、并没有带托管 profile / state。
fn effective_registry_meta<'a>(
    intent: &'a CookieIntent,
    profile_tag: Option<&'a str>,
    existing: Option<&'a SessionEntry>,
    session_active: bool,
    active_known: bool,
) -> Option<RegistryMeta<'a>> {
    match intent {
        CookieIntent::Select { profile, uid } => Some(RegistryMeta {
            kind: SessionKind::Managed,
            cookie_sync: true,
            cookie_source: Some(uid.as_str()),
            profile: if *profile { profile_tag } else { None },
        }),
        CookieIntent::Disable => {
            // 活跃或活跃状态未知时保留归属，避免“暂停同步”把 profile 占用记录也抹掉；
            // 只有“确定已不活跃”才清空。外部目标在仍活跃时也要保留 `external` 标签，
            // 否则 `--no-cookie-sync` 会把它“洗”成 managed。
            let preserve = existing.is_some() && (session_active || !active_known);
            let (cookie_source, profile) = if preserve {
                existing.map_or((None, None), |entry| {
                    (entry.cookie_source.as_deref(), entry.profile.as_deref())
                })
            } else {
                (None, None)
            };
            let kind = if session_active
                && existing.is_some_and(|entry| entry.kind == SessionKind::External)
            {
                // 已知活跃的外部目标：保留 `external` 标签（`--no-cookie-sync` 不能把
                // 远端 Chrome 变成受管浏览器）。活跃状态未知时沿用旧的 managed/disabled。
                SessionKind::External
            } else {
                SessionKind::Managed
            };
            Some(RegistryMeta { kind, cookie_sync: false, cookie_source, profile })
        }
        CookieIntent::Detach { external } => Some(RegistryMeta {
            kind: if *external { SessionKind::External } else { SessionKind::Managed },
            cookie_sync: false,
            cookie_source: None,
            profile: None,
        }),
        CookieIntent::None => {
            if existing.is_some() && active_known && !session_active {
                Some(RegistryMeta {
                    kind: SessionKind::Managed,
                    cookie_sync: false,
                    cookie_source: None,
                    profile: None,
                })
            } else {
                None
            }
        }
    }
}

fn update_registry(
    loaded: &LoadedConfig,
    session: &str,
    meta: &RegistryMeta<'_>,
    session_fallback: bool,
    clear_registry_fallback: bool,
) {
    let store = RegistryStore::new(loaded.paths.registry_path());
    let now = u64::try_from(abx::sync::unix_now()).unwrap_or(0);
    if let Err(err) = store.update(|registry| {
        registry.set_with_source_profile_meta(
            session,
            meta.kind,
            meta.cookie_sync,
            meta.cookie_source,
            meta.profile,
            session_fallback,
            now,
        );
        if clear_registry_fallback {
            registry.clear_scope_fallback();
        }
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
