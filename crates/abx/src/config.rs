//! 有效配置加载：合并环境变量 > 配置文件 > 默认值，并解析出最终生效的路径。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use abx_core::config::{Config, DomainRules};
use abx_core::paths::{Paths, expand_tilde};
use anyhow::{Context, Result, anyhow};

/// 加载后的有效配置：配置对象、路径集合与生效的域规则 / cookie 上限。
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    /// 合并后的配置（环境变量已覆盖）。
    pub config: Config,
    /// 解析后的路径集合（`state_path` / `sidecar_db` 已按配置文件覆盖）。
    pub paths: Paths,
    /// 生效的域过滤规则。
    pub rules: DomainRules,
    /// 生效的最多保留 cookie 条数。
    pub max_cookies: usize,
}

/// 从进程环境与 `~/.config/abx/config.toml` 加载配置。
///
/// # Errors
///
/// 无法确定主目录、配置文件读取/解析失败或环境变量取值非法时返回错误。
pub fn load() -> Result<LoadedConfig> {
    let home = home_dir()?;
    let env: BTreeMap<String, String> = std::env::vars().collect();
    load_from(&home, &|key| env.get(key).cloned())
}

/// 可测试入口：给定主目录与环境变量查找函数加载配置。
///
/// # Errors
///
/// 同 [`load`]。
pub fn load_from<F>(home: &Path, get_env: &F) -> Result<LoadedConfig>
where
    F: Fn(&str) -> Option<String>,
{
    let mut paths = Paths::resolve(home, get_env);
    let config = if paths.config_path.exists() {
        let text = std::fs::read_to_string(&paths.config_path)
            .with_context(|| format!("读取配置文件失败: {}", paths.config_path.display()))?;
        Config::parse(&text).map_err(|e| anyhow!("{e}（文件: {}）", paths.config_path.display()))?
    } else {
        Config::default()
    };
    let mut config = config;
    config.apply_env(get_env).map_err(|e| anyhow!("{e}（来自环境变量）"))?;
    let state_path = resolve_path_override(
        "ABX_STATE_PATH",
        get_env,
        config.state_path.as_deref(),
        &paths.state_path,
        home,
    );
    let sidecar_db = resolve_path_override(
        "ABX_SIDECAR_DB",
        get_env,
        config.sidecar_db.as_deref(),
        &paths.sidecar_db,
        home,
    );
    let rules = config
        .domain_rules()
        .map_err(|e| anyhow!("{e}（文件: {}）", paths.config_path.display()))?;
    let max_cookies = if config.cookie.max == 0 {
        abx_core::config::DEFAULT_COOKIE_MAX
    } else {
        config.cookie.max
    };
    paths.state_path = state_path;
    paths.sidecar_db = sidecar_db;
    Ok(LoadedConfig { config, paths, rules, max_cookies })
}

impl LoadedConfig {
    /// 最终生效的 storageState 路径。
    #[must_use]
    pub fn state_path(&self) -> &Path {
        &self.paths.state_path
    }

    /// 最终生效的 sidecar 路径。
    #[must_use]
    pub fn sidecar_db(&self) -> &Path {
        &self.paths.sidecar_db
    }
}

/// 路径优先级：环境变量（已由 [`Paths::resolve`] 处理）> 配置文件 > 默认值。
fn resolve_path_override<F>(
    env_name: &str,
    get_env: &F,
    config_value: Option<&Path>,
    env_or_default: &Path,
    home: &Path,
) -> PathBuf
where
    F: Fn(&str) -> Option<String>,
{
    if get_env(env_name).is_some_and(|v| !v.is_empty()) {
        return env_or_default.to_path_buf();
    }
    config_value.map_or_else(|| env_or_default.to_path_buf(), |p| expand_tilde(p, home))
}

/// 用于诊断的宽松加载：配置解析失败时退回默认配置，并返回错误信息供 `abx doctor` 展示。
///
/// # Errors
///
/// 无法确定用户主目录时返回错误。
pub fn load_lenient() -> Result<(LoadedConfig, Option<String>)> {
    let home = home_dir()?;
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let get_env = |key: &str| env.get(key).cloned();
    match load_from(&home, &get_env) {
        Ok(loaded) => Ok((loaded, None)),
        Err(err) => {
            let paths = Paths::resolve(&home, get_env);
            let config = Config::default();
            let rules = config.domain_rules().unwrap_or_default();
            let loaded = LoadedConfig {
                config,
                paths,
                rules,
                max_cookies: abx_core::config::DEFAULT_COOKIE_MAX,
            };
            Ok((loaded, Some(format!("{err:#}"))))
        }
    }
}

/// 用户主目录：优先 `HOME`，Windows 回退 `USERPROFILE`。
///
/// # Errors
///
/// 两个变量都未设置时返回错误。
pub fn home_dir() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home));
    }
    #[cfg(windows)]
    if let Some(home) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home));
    }
    Err(anyhow!("无法确定用户主目录（HOME 未设置）"))
}

/// 以原子方式修改 `[node]` 配置并写回文件（保留其他配置段与注释，权限 0600）。
///
/// 配置文件不存在时以默认模板为底稿。
///
/// # Errors
///
/// 读取/解析现有配置、修改回调或写入失败时返回错误。
pub fn update_node_config<F>(path: &Path, update: F) -> Result<()>
where
    F: FnOnce(&mut abx_core::config::NodeConfig) -> Result<()>,
{
    use crate::system::{RealSystem, System};
    use crate::templates::{default_config_toml, merge_node_config};

    let _guard = crate::lock::acquire_lock(path, "配置文件")?;
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => default_config_toml(),
        Err(err) => {
            return Err(err).with_context(|| format!("读取配置文件失败: {}", path.display()));
        }
    };
    let mut config =
        Config::parse(&existing).map_err(|e| anyhow!("{e}（文件: {}）", path.display()))?;
    update(&mut config.node)?;
    let merged = merge_node_config(&existing, &config.node);
    RealSystem.write_file(path, &merged, 0o600)
}

/// 将某个 hub 审批下发的网络 token 原子写回对应 `[[node.hubs]]` 条目。
///
/// # Errors
///
/// 读取/解析配置、找不到 hub 或写入失败时返回错误。
pub fn persist_hub_token(path: &Path, hub_name: &str, token: &str) -> Result<()> {
    update_node_config(path, |node| {
        let hub = node
            .hubs
            .iter_mut()
            .find(|hub| hub.name == hub_name)
            .ok_or_else(|| anyhow!("配置中不存在 hub `{hub_name}`"))?;
        hub.network_token = token.to_string();
        Ok(())
    })
}

/// 将 hub 角色下发的网络共享 token 写回 `[node].network_token`。
///
/// # Errors
///
/// 读取/解析现有配置或写入失败时返回错误。
pub fn persist_node_token(path: &Path, token: &str) -> Result<()> {
    update_node_config(path, |node| {
        node.network_token = token.to_string();
        Ok(())
    })
}

/// 轮换配置文件中的节点网络共享 token（用于 `abx hub revoke` 立即失效被吊销节点的旧 token）。
///
/// 返回 `Ok(true)` 表示已生成并写回新 token；配置文件或 token 为空时返回 `Ok(false)`。
///
/// # Errors
///
/// 读取/解析配置、生成随机数或写入失败时返回错误。
pub fn rotate_node_token(path: &Path) -> Result<bool> {
    use crate::system::{RealSystem, System};
    use crate::templates::merge_node_config;

    let _guard = crate::lock::acquire_lock(path, "配置文件")?;
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(err).with_context(|| format!("读取配置文件失败: {}", path.display()));
        }
    };
    let mut config =
        Config::parse(&text).map_err(|e| anyhow!("{e}（文件: {}）", path.display()))?;
    if config.node.network_token.trim().is_empty() {
        return Ok(false);
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| anyhow!("生成随机 token 失败: {err}"))?;
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut token, "{byte:02x}");
    }
    config.node.network_token = token;
    let merged = merge_node_config(&text, &config.node);
    RealSystem.write_file(path, &merged, 0o600)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn missing_file_uses_defaults() {
        let home = tempfile::tempdir().unwrap();
        let loaded = load_from(home.path(), &|_| None).unwrap();
        assert_eq!(loaded.state_path(), home.path().join(".cache/abx/state.json"));
        assert_eq!(loaded.sidecar_db(), home.path().join(".agentcookie/cookies-plain.db"));
        assert_eq!(loaded.max_cookies, 3000);
    }

    #[test]
    fn config_file_overrides_default_paths_with_tilde_expansion() {
        let home = tempfile::tempdir().unwrap();
        let cfg_dir = home.path().join(".config/abx");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join("config.toml"),
            "state_path = \"~/custom/state.json\"\nsidecar_db = \"/abs/cookies.db\"\n[cookie]\nmax = 50\n",
        )
        .unwrap();
        let loaded = load_from(home.path(), &|_| None).unwrap();
        assert_eq!(loaded.state_path(), home.path().join("custom/state.json"));
        assert_eq!(loaded.sidecar_db(), Path::new("/abs/cookies.db"));
        assert_eq!(loaded.max_cookies, 50);
    }

    #[test]
    fn env_wins_over_config_file() {
        let home = tempfile::tempdir().unwrap();
        let cfg_dir = home.path().join(".config/abx");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(cfg_dir.join("config.toml"), "state_path = \"/from/config.json\"\n").unwrap();
        let env: BTreeMap<&str, &str> =
            [("ABX_STATE_PATH", "/from/env.json")].into_iter().collect();
        let loaded = load_from(home.path(), &|k| env.get(k).map(|v| (*v).to_string())).unwrap();
        assert_eq!(loaded.state_path(), Path::new("/from/env.json"));
    }

    #[test]
    fn invalid_config_reports_path() {
        let home = tempfile::tempdir().unwrap();
        let cfg_dir = home.path().join(".config/abx");
        fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.toml");
        fs::write(&cfg_path, "state_path = [\n").unwrap();
        let err = load_from(home.path(), &|_| None).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("config.toml"), "{msg}");
    }

    #[test]
    fn concurrent_node_config_updates_are_serialized_by_file_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for i in 0..8_u16 {
            let path = path.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                update_node_config(&path, |node| {
                    node.allowed_ports.push(20000 + i);
                    Ok(())
                })
                .unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let text = fs::read_to_string(&path).unwrap();
        let config = Config::parse(&text).unwrap();
        let mut ports = config.node.allowed_ports;
        ports.sort_unstable();
        assert_eq!(ports, (0..8).map(|i| 20000 + i).collect::<Vec<_>>());
    }
}
