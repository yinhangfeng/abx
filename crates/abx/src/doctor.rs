//! `abx doctor`：逐项检查环境、文件、常驻服务与隧道状态（单项失败不 panic）。

use std::ffi::OsStr;
use std::path::Path;

use abx_core::config::CookieSyncMode;
use serde::Serialize;

use crate::agent_browser::{AgentBrowser, is_executable_file};
use crate::config::LoadedConfig;
use crate::cookie_sync::{
    CookieSourceStateKind, KEYCHAIN_AUTH_HINT, cookie_source_state_path, default_source_path,
    parse_cookie_source_state, source_sidecar_path, sources_dir, validate_source_id,
};
use crate::inject::read_state_cookies;
use crate::registry::RegistryStore;
use crate::skill::{DEFAULT_SKILL_NAME, SKILL_MARKER, skill_file_path};
use crate::sync::read_sidecar;
use crate::system::System;
use crate::templates::{
    LAUNCH_AGENT_HUB_FILE, LAUNCH_AGENT_HUB_LABEL, LAUNCH_AGENT_NODE_FILE, LAUNCH_AGENT_NODE_LABEL,
    LAUNCH_AGENT_WATCH_FILE, LAUNCH_AGENT_WATCH_LABEL, PLIST_MARKER, UNIT_ABX_HUB, UNIT_ABX_NODE,
    UNIT_ABX_WATCH,
};

/// 单项检查状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    /// 正常。
    Ok,
    /// 可继续使用但建议处理。
    Warn,
    /// 关键项不可用。
    Fail,
}

/// 单项检查结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    /// 检查项名。
    pub name: String,
    /// 状态。
    pub status: CheckStatus,
    /// 说明。
    pub detail: String,
}

/// doctor 汇总报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    /// 检查项列表。
    pub checks: Vec<Check>,
}

impl DoctorReport {
    /// 是否存在 `fail` 项。
    #[must_use]
    pub fn has_fail(&self) -> bool {
        self.checks.iter().any(|c| c.status == CheckStatus::Fail)
    }

    fn push(&mut self, name: &str, status: CheckStatus, detail: impl Into<String>) {
        self.checks.push(Check { name: name.to_string(), status, detail: detail.into() });
    }
}

fn check_config(
    loaded: &LoadedConfig,
    load_error: Option<&str>,
    sys: &dyn System,
    report: &mut DoctorReport,
) {
    if let Some(err) = load_error {
        report.push("config", CheckStatus::Fail, format!("配置解析失败：{err}"));
    } else if sys.exists(&loaded.paths.config_path) {
        report.push(
            "config",
            CheckStatus::Ok,
            format!("已加载 {}", loaded.paths.config_path.display()),
        );
    } else {
        report.push(
            "config",
            CheckStatus::Warn,
            "未找到 config.toml，使用默认配置（可运行 abx init）",
        );
    }
}

fn check_agent_browser(loaded: &LoadedConfig, report: &mut DoctorReport) {
    match AgentBrowser::resolve(loaded) {
        Ok(browser) => {
            let path = browser.path().display().to_string();
            match browser.version() {
                Ok(version) => {
                    report.push("agent-browser", CheckStatus::Ok, format!("{path}（{version}）"));
                }
                Err(err) => report.push(
                    "agent-browser",
                    CheckStatus::Warn,
                    format!("{path}（版本获取失败：{err:#}）"),
                ),
            }
        }
        Err(err) => report.push(
            "agent-browser",
            CheckStatus::Fail,
            format!(
                "未找到 agent-browser：{err:#}（npm i -g agent-browser 或设置 ABX_AGENT_BROWSER）"
            ),
        ),
    }
}

fn check_abw(path_env: Option<&OsStr>, sys: &dyn System, report: &mut DoctorReport) {
    let version = env!("CARGO_PKG_VERSION");
    let name = format!("abw{}", std::env::consts::EXE_SUFFIX);
    let path = path_env.into_iter().flat_map(std::env::split_paths).find_map(|dir| {
        let candidate = std::path::absolute(dir.join(&name)).ok()?;
        is_executable_file(&candidate).then_some(candidate)
    });
    let Some(path) = path else {
        report.push(
            "abw",
            CheckStatus::Warn,
            format!("PATH 中未找到可执行的 abw（abx {version}）；请检查安装目录与 PATH"),
        );
        return;
    };
    let (status, message) = match path.to_str().map(|p| sys.run(p, &["--version"])) {
        Some(Ok(out)) if out.success => match out.stdout.trim().strip_prefix("abw ") {
            Some(v) if v == version => (CheckStatus::Ok, format!("abw {version}")),
            Some(v)
                if !v.is_empty()
                    && v.len() <= 128
                    && v.bytes().all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b)) =>
            {
                (CheckStatus::Warn, format!("abw {v} 与 abx 版本不一致"))
            }
            _ => (CheckStatus::Warn, "无法识别 abw --version 输出".to_string()),
        },
        _ => (CheckStatus::Warn, "无法执行 abw --version".to_string()),
    };
    let hint = if status == CheckStatus::Warn {
        "；请用 type -a abw 检查 PATH 顺序，优先使用与当前 abx 配套的 abw"
    } else {
        ""
    };
    report.push("abw", status, format!("{}：{message}（abx {version}）{hint}", path.display()));
}

fn check_chrome_cookie_source(loaded: &LoadedConfig, sys: &dyn System, report: &mut DoctorReport) {
    if !(sys.is_macos() || sys.is_linux()) {
        report.push(
            "chrome-cookies",
            CheckStatus::Warn,
            "cookie source 仅支持 macOS/Linux（需本机 Google Chrome）",
        );
        return;
    }
    if sys.is_macos() && !sys.exists(Path::new("/usr/bin/security")) {
        report.push(
            "chrome-cookies",
            CheckStatus::Warn,
            "未找到 /usr/bin/security（macOS 钥匙串命令行工具）",
        );
        return;
    }
    let db = crate::chrome_cookie::db::chrome_cookies_path(&loaded.paths.home);
    if sys.exists(&db) {
        let detail = if sys.is_macos() {
            format!("内置 Chrome Cookie 读取器就绪（{}）", db.display())
        } else {
            format!(
                "已找到 Chrome Cookies 数据库（{}；Linux 支持 Secret Service v11 与 basic/v10，v10 无需 keyring；system keyring 尚未探测，可用 `abx cookie setup-keychain` 验证）",
                db.display()
            )
        };
        report.push("chrome-cookies", CheckStatus::Ok, detail);
    } else {
        report.push(
            "chrome-cookies",
            CheckStatus::Warn,
            format!(
                "未找到 Chrome Cookies 数据库：{}（请确认已打开 Chrome 且使用 Default profile）",
                db.display()
            ),
        );
    }
}

fn check_cookie_source_state(loaded: &LoadedConfig, sys: &dyn System, report: &mut DoctorReport) {
    let path = cookie_source_state_path(&loaded.paths.cache_dir);
    match sys.read_to_string(&path) {
        Ok(Some(text)) => match parse_cookie_source_state(&text) {
            Some(state) => match state.status {
                CookieSourceStateKind::NeedsAuthorization => report.push(
                    "cookie-source",
                    CheckStatus::Warn,
                    format!(
                        "Chrome Cookie 导出需要钥匙串/系统 keyring 授权：{}（{}）",
                        state.last_error.as_deref().unwrap_or("需要钥匙串/系统 keyring 授权"),
                        state.hint.as_deref().unwrap_or(KEYCHAIN_AUTH_HINT)
                    ),
                ),
                CookieSourceStateKind::Error => report.push(
                    "cookie-source",
                    CheckStatus::Warn,
                    format!(
                        "最近一次 Chrome Cookie 导出失败：{}",
                        state.last_error.as_deref().unwrap_or("未知错误")
                    ),
                ),
                CookieSourceStateKind::Ok => report.push(
                    "cookie-source",
                    CheckStatus::Ok,
                    format!(
                        "最近一次 Chrome Cookie 导出成功（at={}）",
                        state.last_success_at.unwrap_or(state.updated_at)
                    ),
                ),
            },
            None => report.push(
                "cookie-source",
                CheckStatus::Warn,
                format!("无法解析 cookie source 状态文件：{}", path.display()),
            ),
        },
        Ok(None) => {}
        Err(err) => report.push(
            "cookie-source",
            CheckStatus::Warn,
            format!("读取 cookie source 状态文件失败：{err:#}"),
        ),
    }
}

fn check_sidecar(path: &Path, sys: &dyn System, report: &mut DoctorReport) {
    if !sys.exists(path) {
        report.push(
            "sidecar",
            CheckStatus::Warn,
            format!("不存在：{}（确认 abx node/hub 已运行且 source 已推送）", path.display()),
        );
        return;
    }
    let mtime = sys.modified(path).map_or_else(|| "未知".to_string(), |t| t.to_string());
    match read_sidecar(path) {
        Ok(rows) => report.push(
            "sidecar",
            CheckStatus::Ok,
            format!("{} 行，mtime={mtime}（{}）", rows.len(), path.display()),
        ),
        Err(_) => {
            report.push(
                "sidecar",
                CheckStatus::Fail,
                format!(
                    "无法读取 sidecar 数据库：{}（请检查 SQLite 格式、表结构与权限）",
                    path.display()
                ),
            );
        }
    }
}

fn check_state(loaded: &LoadedConfig, sys: &dyn System, report: &mut DoctorReport) {
    let path = loaded.state_path();
    if !sys.exists(path) {
        report.push(
            "state",
            CheckStatus::Warn,
            format!("不存在：{}（运行 abx sync 或 abw 后会生成）", path.display()),
        );
        return;
    }
    let mtime = sys.modified(path).map_or_else(|| "未知".to_string(), |t| t.to_string());
    match read_state_cookies(path) {
        Ok(cookies) => report.push(
            "state",
            CheckStatus::Ok,
            format!("{} 条 cookie，mtime={mtime}（{}）", cookies.len(), path.display()),
        ),
        Err(_) => {
            report.push(
                "state",
                CheckStatus::Fail,
                format!("无法读取 state：{}（请检查 JSON 格式与权限）", path.display()),
            );
        }
    }
}

fn check_sink_files(loaded: &LoadedConfig, sys: &dyn System, report: &mut DoctorReport) {
    let home = &loaded.paths.home;
    let marker = default_source_path(home);
    match sys.read_to_string(&marker) {
        Ok(Some(id)) if validate_source_id(id.trim()).is_ok() => {
            check_sidecar(&source_sidecar_path(home, id.trim()), sys, report);
        }
        Ok(None) => {
            let legacy = loaded.sidecar_db();
            // 首次推送前不会有任何快照；已有 state、source 或显式 sidecar 路径时不能误报为等待。
            let absent = |path: &Path| {
                std::fs::symlink_metadata(path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            };
            if absent(legacy)
                && absent(loaded.state_path())
                && absent(&marker)
                && legacy == home.join(".agentcookie/cookies-plain.db")
                && sys.list_dir(&sources_dir(home)).is_ok_and(|entries| entries.is_empty())
            {
                report.push("sidecar", CheckStatus::Ok, "正在等待 source 首次推送快照");
                report.push("state", CheckStatus::Ok, "收到首次快照并同步后生成");
                return;
            }
            check_sidecar(legacy, sys, report);
        }
        _ => report.push(
            "sidecar",
            CheckStatus::Fail,
            format!("默认 source 标记无效或不可读：{}", marker.display()),
        ),
    }
    check_state(loaded, sys, report);
}

fn check_registry(loaded: &LoadedConfig, report: &mut DoctorReport) {
    let path = loaded.paths.registry_path();
    match RegistryStore::new(path.clone()).load() {
        Ok(reg) => {
            let active = reg.entries().filter(|(_, e)| e.injectable()).count();
            report.push(
                "registry",
                CheckStatus::Ok,
                format!("{} 个 session（{} 个活跃 managed）", reg.len(), active),
            );
        }
        Err(err) => report.push("registry", CheckStatus::Warn, format!("读取注册表失败：{err:#}")),
    }
}

fn check_macos_launch_agent(loaded: &LoadedConfig, sys: &dyn System, report: &mut DoctorReport) {
    let dir = loaded.paths.home.join("Library/LaunchAgents");
    let services = [
        (LAUNCH_AGENT_WATCH_FILE, LAUNCH_AGENT_WATCH_LABEL),
        (LAUNCH_AGENT_HUB_FILE, LAUNCH_AGENT_HUB_LABEL),
        (LAUNCH_AGENT_NODE_FILE, LAUNCH_AGENT_NODE_LABEL),
    ];
    let domain = format!("gui/{}", sys.uid().unwrap_or(501));
    let mut found = 0_usize;
    let mut loaded_count = 0_usize;
    let mut summaries = Vec::new();
    for (file, label) in services {
        let plist = dir.join(file);
        match sys.read_to_string(&plist) {
            Ok(Some(text)) => {
                if !text.contains(PLIST_MARKER) {
                    summaries.push(format!("{label}=非 abx 生成"));
                    continue;
                }
                found += 1;
                let target = format!("{domain}/{label}");
                match sys.run("launchctl", &["print", &target]) {
                    Ok(out) if out.success => {
                        loaded_count += 1;
                        summaries.push(format!("{label}=loaded"));
                    }
                    Ok(out) => summaries.push(format!("{label}=not-loaded({})", out.stderr.trim())),
                    Err(err) => {
                        report.push(
                            "service",
                            CheckStatus::Warn,
                            format!("无法执行 launchctl：{err:#}"),
                        );
                        return;
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                report.push(
                    "service",
                    CheckStatus::Warn,
                    format!("读取 LaunchAgent 失败：{err:#}"),
                );
                return;
            }
        }
    }
    if found == 0 {
        report.push("service", CheckStatus::Warn, "未找到 LaunchAgent（运行 abx init）");
    } else {
        let status = if loaded_count == found { CheckStatus::Ok } else { CheckStatus::Warn };
        report.push("service", status, summaries.join(", "));
    }
}

fn check_linux_units(loaded: &LoadedConfig, sys: &dyn System, report: &mut DoctorReport) {
    let home = loaded.paths.home.as_path();
    let units_dir = home.join(".config/systemd/user");
    let units = [UNIT_ABX_WATCH, UNIT_ABX_HUB, UNIT_ABX_NODE];
    let existing: Vec<&str> =
        units.iter().copied().filter(|u| sys.exists(&units_dir.join(u))).collect();
    if existing.is_empty() {
        report.push("service", CheckStatus::Warn, "未找到 systemd user 单元（运行 abx init）");
    } else {
        let mut active = 0_usize;
        let mut summaries = Vec::new();
        for unit in &existing {
            match sys.run("systemctl", &["--user", "is-active", unit]) {
                Ok(out) => {
                    let state = out.stdout.trim().to_string();
                    if out.success && state == "active" {
                        active += 1;
                    }
                    summaries.push(format!("{unit}={state}"));
                }
                Err(err) => {
                    report.push(
                        "service",
                        CheckStatus::Warn,
                        format!(
                            "无法执行 systemctl：{err:#}（可手工运行 systemctl --user status）"
                        ),
                    );
                    return;
                }
            }
        }
        let status = if active == existing.len() { CheckStatus::Ok } else { CheckStatus::Warn };
        report.push("service", status, summaries.join(", "));
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "节点诊断集中汇总角色、凭据、路由、资源授权与 hub 客户端状态"
)]
fn check_node(loaded: &LoadedConfig, sys: &dyn System, report: &mut DoctorReport) {
    let node = &loaded.config.node;
    let has_id = node.id.as_deref().is_some_and(|v| !v.trim().is_empty());
    let has_node_key = node.node_key.as_deref().is_some_and(|v| !v.trim().is_empty());
    let has_root_token = !node.network_token.trim().is_empty();
    let is_hub_role = node.role == Some(abx_core::config::NodeRole::Hub);
    let hub_service_installed = if sys.is_macos() {
        sys.exists(&loaded.paths.home.join("Library/LaunchAgents").join(LAUNCH_AGENT_HUB_FILE))
    } else {
        sys.exists(&loaded.paths.home.join(".config/systemd/user").join(UNIT_ABX_HUB))
    };
    if !has_id && node.hubs.is_empty() && !has_root_token && !has_node_key {
        report.push("node", CheckStatus::Warn, "未配置节点网络（可运行 abx init 配置 [node]）");
        return;
    }
    if !has_root_token && !has_node_key {
        report.push(
            "node",
            CheckStatus::Warn,
            "节点网络缺少凭据（请执行 abx init 自动生成 node_key）",
        );
        return;
    }
    if is_hub_role && !has_node_key {
        report.push(
            "node",
            CheckStatus::Warn,
            "hub 缺少 node_key（重启新版 abx hub 或执行 `abx init --as hub` 自动补齐，旧审批与 token 保留）",
        );
        return;
    }
    if is_hub_role && !has_root_token {
        report.push(
            "node",
            CheckStatus::Warn,
            "hub 缺少 network_token（请执行 `abx init --as hub` 生成；hub 控制面鉴权与 self-uplink 都需要它）",
        );
    }
    if node.hubs.is_empty() && !hub_service_installed && !is_hub_role {
        report.push(
            "node",
            CheckStatus::Warn,
            format!(
                "id={} listen={} 尚未添加 hub（若本机是 hub 角色可忽略；普通 node 请执行 abx node hub add <name> <host:port>）",
                node.id.as_deref().unwrap_or("-"),
                node.listen
            ),
        );
        return;
    }
    let hubs_summary = if node.hubs.is_empty() {
        if is_hub_role {
            format!(
                "self@{}（hub 本机客户端身份）",
                crate::node_client::loopback_listen_address(&node.listen)
                    .unwrap_or_else(|_| node.listen.clone())
            )
        } else {
            "-（尚未添加 hub）".to_string()
        }
    } else {
        node.hubs
            .iter()
            .map(|hub| {
                format!(
                    "{}@{} token={}",
                    hub.name,
                    hub.address,
                    if hub.network_token.trim().is_empty() { "未配置" } else { "已配置" }
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let targets_summary = if node.peers.is_empty() {
        "-".to_string()
    } else {
        node.peers
            .iter()
            .map(|peer| {
                let mut flags = Vec::new();
                if !peer.enabled {
                    flags.push("off");
                }
                if peer.send_cookie {
                    flags.push("send_cookie");
                }
                if peer.allow_chrome {
                    flags.push("allow_chrome");
                }
                format!(
                    "{}=>{}@{}{}",
                    peer.name,
                    peer.node_id,
                    peer.hub,
                    if flags.is_empty() { String::new() } else { format!("({})", flags.join(",")) }
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    report.push(
        "node",
        CheckStatus::Ok,
        format!(
            "role={} id={} listen={} hubs=[{}] peers=[{}] node_key={} cookie_sync={} chrome_access={}",
            node.role.map_or("-", abx_core::config::NodeRole::as_str),
            node.id.as_deref().unwrap_or("-"),
            node.listen,
            hubs_summary,
            targets_summary,
            if has_node_key { "已配置" } else { "未配置" },
            node.cookie_sync.as_str(),
            node.chrome_access.as_str(),
        ),
    );
    if is_hub_role && !node.hubs.is_empty() {
        report.push(
            "node",
            CheckStatus::Warn,
            format!(
                "hub 角色会忽略已配置的 {} 个上游 [[node.hubs]] 条目（hub 客户端只使用自身 self-uplink）",
                node.hubs.len()
            ),
        );
    }
    if node.cookie_sync == CookieSyncMode::Off {
        let send_cookie = node.peers.iter().filter(|peer| peer.enabled && peer.send_cookie).count();
        if send_cookie > 0 {
            report.push(
                "node",
                CheckStatus::Warn,
                format!(
                    "cookie_sync = \"off\" 但 {send_cookie} 个 peer 开启了 send_cookie：出站 cookie 推送不会发生"
                ),
            );
        }
    }
    if node.chrome_access == abx_core::config::ChromeAccessMode::All {
        let allow_chrome =
            node.peers.iter().filter(|peer| peer.enabled && peer.allow_chrome).count();
        if allow_chrome > 0 {
            report.push(
                "node",
                CheckStatus::Warn,
                format!(
                    "chrome_access = \"all\" 时 {allow_chrome} 个 peer 的 allow_chrome 授权不生效（所有已批准节点均可访问；如需白名单请设为 allowlist）"
                ),
            );
        }
    }
}

fn check_skill(loaded: &LoadedConfig, sys: &dyn System, report: &mut DoctorReport) {
    let path = skill_file_path(loaded, DEFAULT_SKILL_NAME);
    match sys.read_to_string(&path) {
        Ok(Some(text)) if text.contains(SKILL_MARKER) => {
            report.push("skill", CheckStatus::Ok, format!("已安装：{}", path.display()));
        }
        Ok(Some(_)) => report.push(
            "skill",
            CheckStatus::Warn,
            format!(
                "{} 存在但不是 abw 改版 skill（可运行 abw skill install --force）",
                path.display()
            ),
        ),
        Ok(None) => {
            report.push("skill", CheckStatus::Warn, "未安装（运行 abw skill install）");
        }
        Err(err) => report.push("skill", CheckStatus::Warn, format!("读取 skill 失败：{err:#}")),
    }
}

/// 执行全部诊断检查。
#[must_use]
pub fn run_doctor_with(
    loaded: &LoadedConfig,
    load_error: Option<&str>,
    sys: &dyn System,
) -> DoctorReport {
    let mut report = DoctorReport { checks: Vec::new() };
    check_config(loaded, load_error, sys, &mut report);
    check_agent_browser(loaded, &mut report);
    check_abw(std::env::var_os("PATH").as_deref(), sys, &mut report);
    match loaded.config.node.cookie_sync {
        CookieSyncMode::Source => {
            check_chrome_cookie_source(loaded, sys, &mut report);
            check_cookie_source_state(loaded, sys, &mut report);
        }
        CookieSyncMode::Sink => check_sink_files(loaded, sys, &mut report),
        CookieSyncMode::Off => {
            for name in ["sidecar", "state"] {
                report.push(name, CheckStatus::Ok, "cookie 同步已关闭，不检查 sink 文件");
            }
        }
    }
    check_registry(loaded, &mut report);
    if sys.is_macos() {
        check_macos_launch_agent(loaded, sys, &mut report);
    } else {
        check_linux_units(loaded, sys, &mut report);
    }
    check_node(loaded, sys, &mut report);
    check_skill(loaded, sys, &mut report);
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use abx_core::config::{Config, DomainRules};
    use abx_core::paths::Paths;
    use anyhow::{Result, anyhow};

    use crate::system::CommandOutput;

    struct FakeSys {
        files: RefCell<BTreeMap<PathBuf, String>>,
        outputs: RefCell<BTreeMap<String, CommandOutput>>,
        is_macos: bool,
        is_linux: bool,
    }

    impl System for FakeSys {
        fn read_to_string(&self, path: &Path) -> Result<Option<String>> {
            Ok(self.files.borrow().get(path).cloned())
        }
        fn write_file(&self, path: &Path, content: &str, _mode: u32) -> Result<()> {
            self.files.borrow_mut().insert(path.to_path_buf(), content.to_string());
            Ok(())
        }
        fn remove_file(&self, path: &Path) -> Result<()> {
            self.files.borrow_mut().remove(path);
            Ok(())
        }
        fn exists(&self, path: &Path) -> bool {
            self.files.borrow().contains_key(path)
        }
        fn list_dir(&self, _dir: &Path) -> Result<Vec<String>> {
            Ok(Vec::new())
        }
        fn create_dir_all(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
        fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput> {
            let key = format!("{program} {}", args.join(" "));
            self.outputs.borrow().get(&key).cloned().ok_or_else(|| anyhow!("未配置命令输出: {key}"))
        }
        fn is_macos(&self) -> bool {
            self.is_macos
        }
        fn is_linux(&self) -> bool {
            self.is_linux
        }
        fn current_exe(&self) -> Result<PathBuf> {
            Ok(PathBuf::from("/tmp/abx"))
        }
        fn uid(&self) -> Option<u32> {
            Some(501)
        }
    }

    fn loaded(home: &Path) -> LoadedConfig {
        LoadedConfig {
            config: Config {
                agent_browser_path: Some(home.join("no-browser")),
                ..Config::default()
            },
            paths: Paths::resolve(home, |_| None),
            rules: DomainRules::default(),
            max_cookies: 3000,
        }
    }

    #[test]
    fn doctor_reports_all_checks_without_panicking() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded(home.path());
        let sys = FakeSys {
            files: RefCell::new(BTreeMap::new()),
            outputs: RefCell::new(BTreeMap::new()),
            is_macos: false,
            is_linux: false,
        };
        let report = run_doctor_with(&loaded, None, &sys);
        let names: Vec<&str> = report.checks.iter().map(|c| c.name.as_str()).collect();
        for expected in [
            "config",
            "abw",
            "agent-browser",
            "sidecar",
            "state",
            "registry",
            "service",
            "node",
            "skill",
        ] {
            assert!(names.contains(&expected), "missing {expected}: {names:?}");
        }
        // 默认 cookie_sync=off 不需要源端 Chrome Cookie 检查。
        assert!(!names.contains(&"chrome-cookies"), "unexpected chrome-cookies check: {names:?}");
        assert!(report.checks.iter().any(|c| c.status != CheckStatus::Ok));
        let json = serde_json::to_value(&report).unwrap();
        let arr = json["checks"].as_array().unwrap();
        assert!(arr.iter().all(|c| c["status"].is_string() && c["detail"].is_string()));
        assert!(arr.iter().any(|c| c["status"] == "warn"));
    }

    #[test]
    fn doctor_checks_linux_source_chrome_cookies() {
        let home = tempfile::tempdir().unwrap();
        let mut source = loaded(home.path());
        source.config.node.cookie_sync = CookieSyncMode::Source;
        let mut files = BTreeMap::new();
        files.insert(
            crate::chrome_cookie::db::chrome_cookies_path(&source.paths.home),
            String::new(),
        );
        let linux_sys = FakeSys {
            files: RefCell::new(files),
            outputs: RefCell::new(BTreeMap::new()),
            is_macos: false,
            is_linux: true,
        };
        let report = run_doctor_with(&source, None, &linux_sys);
        let check = report
            .checks
            .iter()
            .find(|c| c.name == "chrome-cookies")
            .expect("Linux source 应检查 chrome-cookies");
        assert_eq!(check.status, CheckStatus::Ok);
        assert!(check.detail.contains("Secret Service"), "{}", check.detail);
        assert!(check.detail.contains("尚未探测"), "{}", check.detail);
        assert!(check.detail.contains("abx cookie setup-keychain"), "{}", check.detail);
    }

    #[test]
    fn doctor_checks_chrome_cookies_only_for_source_nodes() {
        let home = tempfile::tempdir().unwrap();
        let sys = FakeSys {
            files: RefCell::new(BTreeMap::new()),
            outputs: RefCell::new(BTreeMap::new()),
            is_macos: false,
            is_linux: false,
        };
        for mode in [CookieSyncMode::Sink, CookieSyncMode::Off] {
            let mut loaded = loaded(home.path());
            loaded.config.node.cookie_sync = mode;
            let report = run_doctor_with(&loaded, None, &sys);
            assert!(
                !report.checks.iter().any(|c| c.name == "chrome-cookies"),
                "mode={mode:?} 不应检查 chrome-cookies: {:?}",
                report.checks
            );
        }

        let mut source = loaded(home.path());
        source.config.node.cookie_sync = CookieSyncMode::Source;
        let report = run_doctor_with(&source, None, &sys);
        assert!(!report.checks.iter().any(|c| matches!(c.name.as_str(), "sidecar" | "state")));
        let check = report
            .checks
            .iter()
            .find(|c| c.name == "chrome-cookies")
            .expect("source 应检查 chrome-cookies");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.contains("仅支持 macOS/Linux"), "{}", check.detail);

        // macOS source：`/usr/bin/security` 与 Chrome DB 都存在时通过。
        let mut files = BTreeMap::new();
        files.insert(PathBuf::from("/usr/bin/security"), String::new());
        files.insert(
            crate::chrome_cookie::db::chrome_cookies_path(&source.paths.home),
            String::new(),
        );
        let mac_sys = FakeSys {
            files: RefCell::new(files),
            outputs: RefCell::new(BTreeMap::new()),
            is_macos: true,
            is_linux: false,
        };
        let report = run_doctor_with(&source, None, &mac_sys);
        let check = report
            .checks
            .iter()
            .find(|c| c.name == "chrome-cookies")
            .expect("macOS source 应检查 chrome-cookies");
        assert_eq!(check.status, CheckStatus::Ok);
        assert!(check.detail.contains("内置 Chrome Cookie 读取器就绪"), "{}", check.detail);

        // 缺 /usr/bin/security：只能提示安装/恢复 macOS 钥匙串工具。
        let mut files = BTreeMap::new();
        files.insert(
            crate::chrome_cookie::db::chrome_cookies_path(&source.paths.home),
            String::new(),
        );
        let mac_without_security = FakeSys {
            files: RefCell::new(files),
            outputs: RefCell::new(BTreeMap::new()),
            is_macos: true,
            is_linux: false,
        };
        let report = run_doctor_with(&source, None, &mac_without_security);
        let check = report
            .checks
            .iter()
            .find(|c| c.name == "chrome-cookies")
            .expect("macOS source 应检查 chrome-cookies");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.contains("未找到 /usr/bin/security"), "{}", check.detail);

        // 缺 Chrome Cookies 数据库：提示打开 Chrome 并使用 Default profile。
        let mut files = BTreeMap::new();
        files.insert(PathBuf::from("/usr/bin/security"), String::new());
        let mac_without_db = FakeSys {
            files: RefCell::new(files),
            outputs: RefCell::new(BTreeMap::new()),
            is_macos: true,
            is_linux: false,
        };
        let report = run_doctor_with(&source, None, &mac_without_db);
        let check = report
            .checks
            .iter()
            .find(|c| c.name == "chrome-cookies")
            .expect("macOS source 应检查 chrome-cookies");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.contains("未找到 Chrome Cookies 数据库"), "{}", check.detail);
        assert!(
            check.detail.contains(&source.paths.home.display().to_string()),
            "{}",
            check.detail
        );
    }

    #[test]
    fn doctor_warns_when_cookie_source_needs_keychain_authorization() {
        let home = tempfile::tempdir().unwrap();
        let mut source = loaded(home.path());
        source.config.node.cookie_sync = CookieSyncMode::Source;
        let state_path = cookie_source_state_path(&source.paths.cache_dir);
        let state = crate::cookie_sync::CookieSourceState {
            status: CookieSourceStateKind::NeedsAuthorization,
            updated_at: 100,
            last_success_at: None,
            last_error: Some("keychain timed out".into()),
            hint: Some(KEYCHAIN_AUTH_HINT.into()),
        };
        let sys = FakeSys {
            files: RefCell::new(BTreeMap::from([(
                state_path,
                serde_json::to_string(&state).unwrap(),
            )])),
            outputs: RefCell::new(BTreeMap::new()),
            is_macos: false,
            is_linux: false,
        };
        let report = run_doctor_with(&source, None, &sys);
        let check = report
            .checks
            .iter()
            .find(|c| c.name == "cookie-source")
            .expect("source 有暂停状态时应出现 cookie-source 检查");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.contains("abx cookie setup-keychain"), "{}", check.detail);
        assert!(check.detail.contains("需要钥匙串/系统 keyring 授权"), "{}", check.detail);
    }

    #[cfg(unix)]
    #[test]
    fn abw_checks_first_executable_on_path_not_sibling() {
        let home = tempfile::tempdir().unwrap();
        let dirs =
            [home.path().join("not-executable"), home.path().join("old"), home.path().join("new")];
        let sys = crate::system::RealSystem;
        let version = env!("CARGO_PKG_VERSION");
        for (dir, v, mode) in
            [(&dirs[0], "0.0.1", 0o644), (&dirs[1], "0.0.2", 0o755), (&dirs[2], version, 0o755)]
        {
            sys.write_file(
                &dir.join("abw"),
                &format!("#!/bin/sh\n[ \"$1\" = --version ] || exit 7\necho 'abw {v}'\n"),
                mode,
            )
            .unwrap();
        }
        let probe = |dirs: &[PathBuf]| {
            let mut report = DoctorReport { checks: vec![] };
            check_abw(Some(&std::env::join_paths(dirs).unwrap()), &sys, &mut report);
            report.checks.remove(0)
        };
        let old = probe(&dirs);
        assert_eq!(old.status, CheckStatus::Warn);
        assert!(old.detail.contains(&dirs[1].join("abw").display().to_string()));
        assert!(old.detail.contains("abw 0.0.2") && old.detail.contains(version));
        assert_eq!(probe(&dirs[2..]).status, CheckStatus::Ok);
        let missing = probe(&dirs[..1]);
        assert_eq!(missing.status, CheckStatus::Warn);
        assert!(missing.detail.contains("未找到"));
        sys.write_file(&dirs[1].join("abw"), "#!/bin/sh\necho invalid\n", 0o755).unwrap();
        assert_eq!(probe(&dirs).status, CheckStatus::Warn);
    }

    #[test]
    fn sink_only_waits_before_first_snapshot() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded(home.path());
        let sys = crate::system::RealSystem;
        let probe = || {
            let mut report = DoctorReport { checks: vec![] };
            check_sink_files(&loaded, &sys, &mut report);
            report.checks
        };
        let waiting = probe();
        assert_eq!(waiting.len(), 2);
        assert!(waiting.iter().all(|c| c.status == CheckStatus::Ok && c.detail.contains("首次")));
        let marker = default_source_path(home.path());
        sys.write_file(&marker, "../invalid", 0o600).unwrap();
        assert_eq!(probe()[0].status, CheckStatus::Fail);
        sys.write_file(&marker, "source-a", 0o600).unwrap();
        let missing = probe();
        assert!(missing.iter().all(|c| c.status == CheckStatus::Warn));
        let path = source_sidecar_path(home.path(), "source-a");
        assert!(missing[0].detail.contains(&path.display().to_string()));
        sys.write_file(&path, "not a database", 0o600).unwrap();
        sys.write_file(loaded.state_path(), "not a state", 0o600).unwrap();
        assert!(probe().iter().all(|c| c.status == CheckStatus::Fail));
    }

    #[test]
    fn doctor_macos_launch_agent_active_ok() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded(home.path());
        let mut files = BTreeMap::new();
        let plist = home.path().join("Library/LaunchAgents").join(LAUNCH_AGENT_WATCH_FILE);
        files.insert(plist, format!("{PLIST_MARKER}\n<plist/>"));
        let mut outputs = BTreeMap::new();
        let key = format!("launchctl print gui/501/{LAUNCH_AGENT_WATCH_LABEL}");
        outputs.insert(
            key,
            CommandOutput {
                code: Some(0),
                success: true,
                stdout: "ok".into(),
                stderr: String::new(),
            },
        );
        let sys = FakeSys {
            files: RefCell::new(files),
            outputs: RefCell::new(outputs),
            is_macos: true,
            is_linux: false,
        };
        let report = run_doctor_with(&loaded, None, &sys);
        let service = report.checks.iter().find(|c| c.name == "service").unwrap();
        assert_eq!(service.status, CheckStatus::Ok, "{}", service.detail);
    }

    #[test]
    fn doctor_linux_units_active_ok() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded(home.path());
        let mut files = BTreeMap::new();
        for unit in [crate::templates::UNIT_AGENTCOOKIE_SINK, UNIT_ABX_WATCH] {
            files.insert(
                home.path().join(".config/systemd/user").join(unit),
                "# managed by abx\n".into(),
            );
        }
        let mut outputs = BTreeMap::new();
        for unit in [crate::templates::UNIT_AGENTCOOKIE_SINK, UNIT_ABX_WATCH] {
            outputs.insert(
                format!("systemctl --user is-active {unit}"),
                CommandOutput {
                    code: Some(0),
                    success: true,
                    stdout: "active\n".into(),
                    stderr: String::new(),
                },
            );
        }
        let sys = FakeSys {
            files: RefCell::new(files),
            outputs: RefCell::new(outputs),
            is_macos: false,
            is_linux: false,
        };
        let report = run_doctor_with(&loaded, None, &sys);
        let service = report.checks.iter().find(|c| c.name == "service").unwrap();
        assert_eq!(service.status, CheckStatus::Ok, "{}", service.detail);
        assert!(report.checks.iter().all(|c| c.name != "remote" && c.name != "port"));
    }

    #[test]
    fn doctor_node_without_hub_warns_only_when_hub_service_absent() {
        let home = tempfile::tempdir().unwrap();
        let mut loaded = loaded(home.path());
        loaded.config.node.id = Some("mac-1".into());
        loaded.config.node.network_token = "secret".into();
        let sys = FakeSys {
            files: RefCell::new(BTreeMap::new()),
            outputs: RefCell::new(BTreeMap::new()),
            is_macos: false,
            is_linux: false,
        };
        let report = run_doctor_with(&loaded, None, &sys);
        let node = report.checks.iter().find(|c| c.name == "node").unwrap();
        assert_eq!(node.status, CheckStatus::Warn, "{}", node.detail);
        assert!(node.detail.contains("尚未添加 hub"), "{}", node.detail);

        sys.files.borrow_mut().insert(
            home.path().join(".config/systemd/user").join(UNIT_ABX_HUB),
            "# managed by abx\n".into(),
        );
        let report = run_doctor_with(&loaded, None, &sys);
        let node = report.checks.iter().find(|c| c.name == "node").unwrap();
        assert_eq!(node.status, CheckStatus::Ok, "{}", node.detail);
    }

    #[test]
    fn doctor_node_warns_for_mismatched_role_and_peer_combinations() {
        let home = tempfile::tempdir().unwrap();
        let mut loaded = loaded(home.path());
        loaded.config.node = Config::parse(
            "[node]\nrole = \"hub\"\nid = \"hub-a\"\nlisten = \"127.0.0.1:7940\"\nnode_key = \"kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\"\ncookie_sync = \"off\"\nchrome_access = \"all\"\n\n[[node.hubs]]\nname = \"up\"\naddress = \"127.0.0.1:7941\"\nnetwork_token = \"t\"\n\n[[node.peers]]\nname = \"leaf\"\nhub = \"hub-a\"\nnode_id = \"leaf\"\nenabled = true\nsend_cookie = true\nallow_chrome = true\n",
        )
        .unwrap()
        .node;
        let sys = FakeSys {
            files: RefCell::new(BTreeMap::new()),
            outputs: RefCell::new(BTreeMap::new()),
            is_macos: false,
            is_linux: false,
        };
        let mut report = DoctorReport { checks: Vec::new() };
        check_node(&loaded, &sys, &mut report);
        let details: Vec<&str> = report.checks.iter().map(|c| c.detail.as_str()).collect();
        assert!(
            details.iter().any(|d| d.contains("缺少 network_token")),
            "应告警 hub 缺少 token: {details:?}"
        );
        assert!(
            details.iter().any(|d| d.contains("忽略已配置的 1 个上游")),
            "应告警 hub 角色忽略 [[node.hubs]]: {details:?}"
        );
        assert!(
            details
                .iter()
                .any(|d| d.contains("cookie_sync = \"off\"") && d.contains("send_cookie")),
            "应告警 off + send_cookie: {details:?}"
        );
        assert!(
            details
                .iter()
                .any(|d| d.contains("chrome_access = \"all\"") && d.contains("allow_chrome")),
            "应告警 all + allow_chrome: {details:?}"
        );
        assert!(report.checks.iter().any(|c| c.status == CheckStatus::Warn));
    }
}
