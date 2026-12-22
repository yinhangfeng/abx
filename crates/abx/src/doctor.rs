//! `abx doctor`：逐项检查环境、文件、常驻服务与隧道状态（单项失败不 panic）。

use abx_core::config::CookieSyncMode;
use serde::Serialize;

use crate::agent_browser::AgentBrowser;
use crate::agentcookie::resolve_binary;
use crate::config::LoadedConfig;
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

fn check_agentcookie(loaded: &LoadedConfig, sys: &dyn System, report: &mut DoctorReport) {
    let get_env = |key: &str| std::env::var(key).ok();
    if let Some(binary) = resolve_binary(&loaded.paths, &get_env, sys) {
        let path = binary.display().to_string();
        let version = match sys.run(&path, &["version"]) {
            Ok(out) if out.success => out.stdout.trim().to_string(),
            Ok(out) => format!("version 退出码 {:?}：{}", out.code, out.stderr.trim()),
            Err(err) => format!("version 执行失败：{err:#}"),
        };
        let status = if version.contains("执行失败") || version.contains("退出码") {
            CheckStatus::Warn
        } else {
            CheckStatus::Ok
        };
        report.push("agentcookie", status, format!("{path}（{version}）"));
    } else {
        report.push(
            "agentcookie",
            CheckStatus::Warn,
            "source 节点未找到托管 agentcookie（运行 abx init 下载，或设置 ABX_AGENTCOOKIE）",
        );
    }
}

fn check_sidecar(loaded: &LoadedConfig, sys: &dyn System, report: &mut DoctorReport) {
    let path = crate::cookie_sync::resolve_sidecar_path(loaded, None)
        .unwrap_or_else(|_| loaded.sidecar_db().to_path_buf());
    if !sys.exists(&path) {
        report.push(
            "sidecar",
            CheckStatus::Warn,
            format!("不存在：{}（确认 abx node/hub 已运行且 source 已推送）", path.display()),
        );
        return;
    }
    let mtime = sys.modified(&path).map_or_else(|| "未知".to_string(), |t| t.to_string());
    match read_sidecar(&path) {
        Ok(rows) => report.push(
            "sidecar",
            CheckStatus::Ok,
            format!("{} 行，mtime={mtime}（{}）", rows.len(), path.display()),
        ),
        Err(err) => {
            report.push("sidecar", CheckStatus::Warn, format!("读取失败：{err:#}（{mtime}）"));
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
        Err(err) => {
            report.push("state", CheckStatus::Fail, format!("解析失败：{err:#}（mtime={mtime}）"));
        }
    }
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

fn check_node(loaded: &LoadedConfig, sys: &dyn System, report: &mut DoctorReport) {
    let node = &loaded.config.node;
    let has_id = node.id.as_deref().is_some_and(|v| !v.trim().is_empty());
    let has_node_key = node.node_key.as_deref().is_some_and(|v| !v.trim().is_empty());
    let has_root_token = !node.network_token.trim().is_empty();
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
    if node.hubs.is_empty() && !hub_service_installed {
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
        "-（hub 自身或尚未添加 hub）".to_string()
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
            "id={} listen={} hubs=[{}] peers=[{}] node_key={} cookie_sync={} chrome_access={}",
            node.id.as_deref().unwrap_or("-"),
            node.listen,
            hubs_summary,
            targets_summary,
            if has_node_key { "已配置" } else { "未配置" },
            node.cookie_sync.as_str(),
            node.chrome_access.as_str(),
        ),
    );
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
    // 仅 source 节点需要 agentcookie 读取本机 Chrome；sink/off 节点不应因缺少它产生告警。
    if loaded.config.node.cookie_sync == CookieSyncMode::Source {
        check_agentcookie(loaded, sys, &mut report);
    }
    check_sidecar(loaded, sys, &mut report);
    check_state(loaded, sys, &mut report);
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
        fn copy_file(&self, _src: &Path, _dst: &Path, _mode: u32) -> Result<()> {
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
        fn current_exe(&self) -> Result<PathBuf> {
            Ok(PathBuf::from("/tmp/abx"))
        }
        fn uid(&self) -> Option<u32> {
            Some(501)
        }
    }

    fn loaded(home: &Path) -> LoadedConfig {
        LoadedConfig {
            config: Config::default(),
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
        };
        let report = run_doctor_with(&loaded, None, &sys);
        let names: Vec<&str> = report.checks.iter().map(|c| c.name.as_str()).collect();
        for expected in
            ["config", "agent-browser", "sidecar", "state", "registry", "service", "node", "skill"]
        {
            assert!(names.contains(&expected), "missing {expected}: {names:?}");
        }
        // 默认 cookie_sync=off 不需要 agentcookie，不应出现该项检查。
        assert!(!names.contains(&"agentcookie"), "unexpected agentcookie check: {names:?}");
        assert!(report.checks.iter().any(|c| c.status != CheckStatus::Ok));
        let json = serde_json::to_value(&report).unwrap();
        let arr = json["checks"].as_array().unwrap();
        assert!(arr.iter().all(|c| c["status"].is_string() && c["detail"].is_string()));
        assert!(arr.iter().any(|c| c["status"] == "warn"));
    }

    #[test]
    fn doctor_checks_agentcookie_only_for_source_nodes() {
        let home = tempfile::tempdir().unwrap();
        let sys = FakeSys {
            files: RefCell::new(BTreeMap::new()),
            outputs: RefCell::new(BTreeMap::new()),
            is_macos: false,
        };
        for mode in [CookieSyncMode::Sink, CookieSyncMode::Off] {
            let mut loaded = loaded(home.path());
            loaded.config.node.cookie_sync = mode;
            let report = run_doctor_with(&loaded, None, &sys);
            assert!(
                !report.checks.iter().any(|c| c.name == "agentcookie"),
                "mode={mode:?} 不应检查 agentcookie: {:?}",
                report.checks
            );
        }

        let mut source = loaded(home.path());
        source.config.node.cookie_sync = CookieSyncMode::Source;
        let report = run_doctor_with(&source, None, &sys);
        let check = report
            .checks
            .iter()
            .find(|c| c.name == "agentcookie")
            .expect("source 应检查 agentcookie");
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.detail.contains("source 节点"), "{}", check.detail);
        assert!(check.detail.contains("ABX_AGENTCOOKIE"), "{}", check.detail);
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
        let sys =
            FakeSys { files: RefCell::new(files), outputs: RefCell::new(outputs), is_macos: true };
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
        let sys =
            FakeSys { files: RefCell::new(files), outputs: RefCell::new(outputs), is_macos: false };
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
}
