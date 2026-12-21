//! 节点网络 token 变化后，同步 agentcookie 的 `security.shared_secret` 并重启对应服务。
//!
//! agentcookie v1.11 的正式凭据是配对密钥（`peer.hostname` + `keys/`），同时保留
//! `security.shared_secret` 作为兼容路径（要求至少 32 字节）。abx 由节点网络共享
//! token 派生该密钥，避免每台机器手工复制；审批通过或 token 轮换后自动更新 YAML。

use std::path::Path;

use abx_core::config::{Config, CookieSyncMode};
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::sync::unix_now;
use crate::system::System;
use crate::templates::{self, DEFAULT_CHROME_DB_REL};

/// 使用真实系统刷新本机 cookie 同步配置（供 `abx node` / `abx hub` 运行期调用）。
///
/// # Errors
///
/// 配置读取/解析失败、YAML 写入失败或重启 cookie 服务失败时返回错误。
pub fn refresh_cookie_sync_for_token(
    home: &Path,
    config_path: &Path,
    network_token: &str,
) -> Result<bool> {
    let sys = crate::system::RealSystem;
    let result = refresh_with_system(home, config_path, network_token, &sys);
    record_refresh_status(home, &sys, &result);
    result
}

/// 最近一次运行期 cookie 刷新结果（供 `abx status` / `abx doctor` 展示）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieRefreshStatus {
    /// 刷新完成时间（Unix 秒）。
    pub at: i64,
    /// 刷新是否成功。
    pub ok: bool,
    /// 配置是否发生变化（false 表示幂等跳过重启）。
    pub changed: bool,
    /// 失败原因（成功时为 None）。
    pub error: Option<String>,
}

fn refresh_status_path(home: &Path) -> std::path::PathBuf {
    home.join(".cache/abx/cookie-refresh.json")
}

fn record_refresh_status(home: &Path, sys: &dyn System, result: &Result<bool>) {
    let (ok, changed, error) = match result {
        Ok(changed) => (true, *changed, None),
        Err(err) => (false, false, Some(format!("{err:#}"))),
    };
    let status = CookieRefreshStatus { at: unix_now(), ok, changed, error };
    let Ok(json) = serde_json::to_string(&status) else {
        return;
    };
    let path = refresh_status_path(home);
    if let Some(parent) = path.parent()
        && !sys.exists(parent)
    {
        let _ = sys.create_dir_all(parent);
    }
    let _ = sys.write_file(&path, &json, 0o600);
}

/// 读取最近一次运行期 cookie 刷新状态；不存在或损坏时返回 None。
#[must_use]
pub fn read_cookie_refresh_status(
    cache_dir: &Path,
    sys: &dyn System,
) -> Option<CookieRefreshStatus> {
    let path = cache_dir.join("cookie-refresh.json");
    let text = sys.read_to_string(&path).ok().flatten()?;
    serde_json::from_str(&text).ok()
}

pub(crate) fn refresh_with_system(
    home: &Path,
    config_path: &Path,
    network_token: &str,
    sys: &dyn System,
) -> Result<bool> {
    let token = network_token.trim();
    if token.is_empty() {
        return Ok(false);
    }
    let text = sys
        .read_to_string(config_path)?
        .ok_or_else(|| anyhow!("配置文件不存在: {}", config_path.display()))?;
    let config =
        Config::parse(&text).map_err(|err| anyhow!("{err}（文件: {}）", config_path.display()))?;
    let mode = config.node.cookie_sync;
    if mode == CookieSyncMode::Source && !sys.is_macos() {
        return Err(anyhow!("cookie source 仅支持 macOS（Google Chrome 所在机器）"));
    }
    let secret = templates::agentcookie_shared_secret(token);
    let changed = match mode {
        CookieSyncMode::Off => {
            cleanup_cookie_services_off(home, sys)?;
            return Ok(false);
        }
        CookieSyncMode::Source => {
            let sink_url = format!("http://{}", abx_core::config::COOKIE_FORWARD_LISTEN);
            let path = home.join(".config/agentcookie/source.yaml");
            let chrome_db = home.join(DEFAULT_CHROME_DB_REL).to_string_lossy().into_owned();
            let existing = sys.read_to_string(&path)?;
            let (content, changed) =
                templates::merge_source_yaml(existing.as_deref(), &sink_url, &chrome_db, &secret);
            if changed {
                write_cookie_yaml(sys, &path, existing.as_deref(), &content)?;
            }
            changed
        }
        CookieSyncMode::Sink => {
            let listen = format!("127.0.0.1:{}", abx_core::config::COOKIE_SINK_PORT);
            let path = home.join(".config/agentcookie/sink.yaml");
            let existing = sys.read_to_string(&path)?;
            let (content, changed) =
                templates::merge_sink_yaml(existing.as_deref(), &listen, &secret);
            if changed {
                write_cookie_yaml(sys, &path, existing.as_deref(), &content)?;
            }
            changed
        }
    };
    if changed {
        restart_cookie_service(sys, home, mode)?;
    }
    Ok(changed)
}

fn write_cookie_yaml(
    sys: &dyn System,
    path: &Path,
    existing: Option<&str>,
    content: &str,
) -> Result<()> {
    if let Some(old) = existing {
        let backup = unique_cookie_backup_path(sys, path);
        sys.write_file(&backup, old, 0o600)?;
    }
    if let Some(parent) = path.parent()
        && !sys.exists(parent)
    {
        sys.create_dir_all(parent)?;
    }
    sys.write_file(path, content, 0o600)
}

fn unique_cookie_backup_path(sys: &dyn System, path: &Path) -> std::path::PathBuf {
    let ts = unix_now();
    let dir = path.parent().unwrap_or_else(|| Path::new(""));
    let name =
        path.file_name().map_or_else(|| "backup".into(), |n| n.to_string_lossy().into_owned());
    let mut candidate = dir.join(format!("{name}.bak.{ts}"));
    let mut counter = 2u64;
    while sys.exists(&candidate) {
        candidate = dir.join(format!("{name}.bak.{ts}.{counter}"));
        counter += 1;
    }
    candidate
}

/// `cookie_sync=off` 时停止并移除 abx 托管的旧 cookie 服务，避免同机残留仍在运行。
fn cleanup_cookie_services_off(home: &Path, sys: &dyn System) -> Result<()> {
    if sys.is_macos() {
        let domain = format!("gui/{}", sys.uid().unwrap_or(501));
        for (label, file) in [
            (templates::LAUNCH_AGENT_LABEL, templates::LAUNCH_AGENT_FILE),
            (templates::LAUNCH_AGENT_SINK_LABEL, templates::LAUNCH_AGENT_SINK_FILE),
            (templates::LAUNCH_AGENT_WATCH_LABEL, templates::LAUNCH_AGENT_WATCH_FILE),
        ] {
            let path = home.join("Library/LaunchAgents").join(file);
            let Some(text) = sys.read_to_string(&path)? else {
                continue;
            };
            if !text.contains(templates::PLIST_MARKER) {
                continue;
            }
            let target = format!("{domain}/{label}");
            let _ = sys.run("launchctl", &["bootout", &target]);
            let _ = sys.run("launchctl", &["disable", &target]);
            sys.remove_file(&path)?;
        }
    } else {
        let mut removed_any = false;
        for unit in [templates::UNIT_AGENTCOOKIE_SINK, templates::UNIT_ABX_WATCH] {
            let path = home.join(".config/systemd/user").join(unit);
            let Some(text) = sys.read_to_string(&path)? else {
                continue;
            };
            if !text.contains(templates::MANAGED_MARKER) {
                continue;
            }
            let _ = sys.run("systemctl", &["--user", "stop", unit]);
            let _ = sys.run("systemctl", &["--user", "disable", unit]);
            sys.remove_file(&path)?;
            removed_any = true;
        }
        if removed_any {
            let _ = sys.run("systemctl", &["--user", "daemon-reload"]);
        }
    }
    Ok(())
}

fn restart_cookie_service(sys: &dyn System, home: &Path, mode: CookieSyncMode) -> Result<()> {
    match mode {
        CookieSyncMode::Off => Ok(()),
        CookieSyncMode::Source => {
            let plist = home.join("Library/LaunchAgents").join(templates::LAUNCH_AGENT_FILE);
            reload_launch_agent(sys, templates::LAUNCH_AGENT_LABEL, &plist)
        }
        CookieSyncMode::Sink => {
            if sys.is_macos() {
                let plist =
                    home.join("Library/LaunchAgents").join(templates::LAUNCH_AGENT_SINK_FILE);
                reload_launch_agent(sys, templates::LAUNCH_AGENT_SINK_LABEL, &plist)
            } else {
                let unit = templates::UNIT_AGENTCOOKIE_SINK;
                let enable = sys.run("systemctl", &["--user", "enable", unit])?;
                if !enable.success {
                    return Err(anyhow!(
                        "启用 {unit} 失败: {}；请手工执行: systemctl --user enable {unit}",
                        enable.stderr.trim()
                    ));
                }
                let out = sys.run("systemctl", &["--user", "restart", unit])?;
                if out.success {
                    Ok(())
                } else {
                    Err(anyhow!(
                        "启动/重启 {unit} 失败: {}；请手工执行: systemctl --user enable --now {unit}",
                        out.stderr.trim()
                    ))
                }
            }
        }
    }
}

fn reload_launch_agent(sys: &dyn System, label: &str, plist: &Path) -> Result<()> {
    let domain = format!("gui/{}", sys.uid().unwrap_or(501));
    let target = format!("{domain}/{label}");
    let _ = sys.run("launchctl", &["bootout", &target]);
    let _ = sys.run("launchctl", &["enable", &target]);
    let plist_str = plist.to_string_lossy().into_owned();
    let mut last_error = String::new();
    for attempt in 0..3 {
        match sys.run("launchctl", &["bootstrap", &domain, &plist_str]) {
            Ok(out) if out.success => return Ok(()),
            Ok(out) => last_error = out.stderr.trim().to_string(),
            Err(err) => {
                return Err(anyhow!(
                    "无法执行 launchctl（{err:#}）；请手工执行: launchctl bootstrap {domain} \"{}\"",
                    plist.display()
                ));
            }
        }
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }
    Err(anyhow!(
        "重启 {label} 失败: {last_error}；请手工执行: launchctl bootstrap {domain} \"{}\"",
        plist.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_records_status_for_success_and_failure() {
        let home = tempfile::tempdir().unwrap();
        let config_path = home.path().join("config.toml");
        std::fs::write(&config_path, "[node]\ncookie_sync = \"off\"\n").unwrap();
        let changed =
            refresh_cookie_sync_for_token(home.path(), &config_path, "token-123").unwrap();
        assert!(!changed);
        let status =
            read_cookie_refresh_status(&home.path().join(".cache/abx"), &crate::system::RealSystem)
                .unwrap();
        assert!(status.ok);
        assert!(!status.changed);
        assert!(status.error.is_none());

        let missing = home.path().join("missing.toml");
        assert!(refresh_cookie_sync_for_token(home.path(), &missing, "token-123").is_err());
        let failed =
            read_cookie_refresh_status(&home.path().join(".cache/abx"), &crate::system::RealSystem)
                .unwrap();
        assert!(!failed.ok);
        assert!(failed.error.is_some());
    }
}
