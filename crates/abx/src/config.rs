//! 有效配置加载：合并环境变量 > 配置文件 > 默认值，并解析出最终生效的路径。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use abx_core::config::{Config, DomainRules, NodeConfig, NodeRole};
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
    F: FnOnce(&mut NodeConfig) -> Result<()>,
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
pub fn persist_hub_token(path: &Path, hub_ref: &str, token: &str) -> Result<()> {
    update_node_config(path, |node| {
        let hub = node
            .hubs
            .iter_mut()
            .find(|hub| hub.canonical_id() == hub_ref || hub.name == hub_ref)
            .ok_or_else(|| anyhow!("配置中不存在 hub `{hub_ref}`"))?;
        hub.network_token = token.to_string();
        Ok(())
    })
}

/// 将从 hub 握手/注册响应获知的稳定 uid 与当前显示名写回对应 `[[node.hubs]]` 条目，
/// 并迁移旧条目对 hub 的引用与 peer 目标 uid。返回是否实际写入了配置。
///
/// 旧配置首次连接到新版 hub 时，`key_salt` 会保留旧本地名，避免派生密钥变化要求重新审批。
///
/// # Errors
///
/// 读取/解析配置、未找到 hub 或写入失败时返回错误。
pub fn persist_hub_info(path: &Path, hub_ref: &str, hub_uid: &str, hub_name: &str) -> Result<bool> {
    use crate::system::{RealSystem, System};
    use crate::templates::merge_node_config;

    if hub_uid.trim().is_empty() || hub_name.trim().is_empty() {
        return Ok(false);
    }
    let _guard = crate::lock::acquire_lock(path, "配置文件")?;
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(err).with_context(|| format!("读取配置文件失败: {}", path.display()));
        }
    };
    let mut config =
        Config::parse(&existing).map_err(|e| anyhow!("{e}（文件: {}）", path.display()))?;
    let Some(index) = config
        .node
        .hubs
        .iter()
        .position(|hub| hub.canonical_id() == hub_ref || hub.name == hub_ref)
    else {
        return Ok(false);
    };
    let old_canonical = config.node.hubs[index].canonical_id().to_string();
    let old_name = config.node.hubs[index].name.clone();
    let mut changed = false;
    {
        let hub = &mut config.node.hubs[index];
        if hub.uid.trim() != hub_uid.trim() || hub.name.trim() != hub_name.trim() {
            if hub.key_salt.trim().is_empty()
                && !old_canonical.is_empty()
                && old_canonical != hub_uid.trim()
            {
                hub.key_salt.clone_from(&old_canonical);
            }
            hub.uid = hub_uid.trim().to_string();
            hub.name = hub_name.trim().to_string();
            changed = true;
        }
    }
    for peer in &mut config.node.peers {
        if peer.hub == old_canonical || peer.hub == old_name {
            peer.hub = hub_uid.trim().to_string();
            changed = true;
        }
        if peer.hub == hub_uid.trim() && peer.node_id == "hub" && peer.node_uid.trim().is_empty() {
            peer.node_uid = hub_uid.trim().to_string();
            changed = true;
        }
    }
    if !changed {
        return Ok(false);
    }
    let merged = merge_node_config(&existing, &config.node);
    Config::parse(&merged).map_err(|e| anyhow!("{e}（文件: {}）", path.display()))?;
    RealSystem.write_file(path, &merged, 0o600)?;
    Ok(true)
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

fn generate_random_hex_32() -> Result<String> {
    use std::fmt::Write as _;

    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| anyhow!("生成随机密钥失败: {err}"))?;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

fn node_key_missing(node: &NodeConfig) -> bool {
    node.node_key.as_deref().is_none_or(|value| value.trim().is_empty())
}

/// 旧版 hub 配置的形态：没有显式角色，没有 `[[node.hubs]]`，但有 hub 共享 token。
///
/// 旧版 `abx init --as hub` 会清空 `node_key`；为区分“有 key 但尚未添加 hub 的普通 node”，
/// 只有在角色显式缺失且缺少 `node_key`（或由 `abx hub` 启动流程显式接管）时才迁移。
fn looks_like_unmigrated_hub(node: &NodeConfig) -> bool {
    node.role.is_none()
        && node.hubs.is_empty()
        && !node.network_token.trim().is_empty()
        && node_key_missing(node)
}

/// `abx hub` 启动前确保 hub 配置具备一等节点身份：显式 `role = "hub"` 与非空 `node_key`。
///
/// 只对 hub 形态（无 `[[node.hubs]]`）或显式 `role = "hub"` 生效；保留 `id` / `listen` /
/// `network_token` / peers / 审批注册表，不轮换 token，幂等且通过文件锁串行化。
///
/// # Errors
///
/// 读取/解析配置、生成密钥或写入失败时返回错误。
pub fn ensure_hub_startup(path: &Path) -> Result<()> {
    use crate::system::{RealSystem, System};
    use crate::templates::merge_node_config;

    let _guard = crate::lock::acquire_lock(path, "配置文件")?;
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err).with_context(|| format!("读取配置文件失败: {}", path.display()));
        }
    };
    let mut config =
        Config::parse(&existing).map_err(|e| anyhow!("{e}（文件: {}）", path.display()))?;
    let mut changed = false;
    let hub_shaped = config.node.hubs.is_empty() && !config.node.network_token.trim().is_empty();
    if config.node.role.is_none() && hub_shaped {
        config.node.role = Some(NodeRole::Hub);
        changed = true;
    }
    let needs_identity =
        config.node.role == Some(NodeRole::Hub) || (config.node.role.is_none() && hub_shaped);
    if needs_identity && node_key_missing(&config.node) {
        config.node.node_key = Some(generate_random_hex_32()?);
        changed = true;
    }
    if needs_identity
        && config.node.uid.as_deref().is_none_or(|uid| uid.trim().is_empty())
        && let Some(uid) = config.node.resolved_uid()
    {
        config.node.uid = Some(uid);
        changed = true;
    }
    if !changed {
        return Ok(());
    }
    let merged = merge_node_config(&existing, &config.node);
    // 确保写回后的配置仍可解析，避免迁移产生损坏配置。
    Config::parse(&merged).map_err(|e| anyhow!("{e}（文件: {}）", path.display()))?;
    RealSystem.write_file(path, &merged, 0o600)?;
    Ok(())
}

/// 客户端命令（`abw nodes` / `abw --cdp node://` / `abx connect`）运行前迁移旧版 hub 配置。
///
/// 仅在旧 hub 形态（缺角色且缺 `node_key`）或显式 hub 角色缺 `node_key` 时补写；
/// 不会改动普通 node 配置。幂等并由文件锁保护。
///
/// # Errors
///
/// 配置文件读取/解析、生成密钥或写入失败时返回错误。
pub fn ensure_hub_client_config(path: &Path) -> Result<()> {
    use crate::system::{RealSystem, System};
    use crate::templates::merge_node_config;

    let _guard = crate::lock::acquire_lock(path, "配置文件")?;
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err).with_context(|| format!("读取配置文件失败: {}", path.display()));
        }
    };
    let mut config =
        Config::parse(&existing).map_err(|e| anyhow!("{e}（文件: {}）", path.display()))?;
    let mut changed = false;
    if looks_like_unmigrated_hub(&config.node) {
        config.node.role = Some(NodeRole::Hub);
        changed = true;
    }
    let needs_key = config.node.role == Some(NodeRole::Hub) && node_key_missing(&config.node);
    if needs_key {
        config.node.node_key = Some(generate_random_hex_32()?);
        changed = true;
    }
    if config.node.role == Some(NodeRole::Hub)
        && config.node.uid.as_deref().is_none_or(|uid| uid.trim().is_empty())
        && let Some(uid) = config.node.resolved_uid()
    {
        config.node.uid = Some(uid);
        changed = true;
    }
    if !changed {
        return Ok(());
    }
    let merged = merge_node_config(&existing, &config.node);
    Config::parse(&merged).map_err(|e| anyhow!("{e}（文件: {}）", path.display()))?;
    RealSystem.write_file(path, &merged, 0o600)
}

/// 读取配置，并在必要时完成旧版 hub 配置迁移（客户端命令使用）。
///
/// # Errors
///
/// 主目录/配置读取失败，或迁移写回失败时返回错误。
pub fn load_for_node_client() -> Result<LoadedConfig> {
    let loaded = load()?;
    let node = &loaded.config.node;
    let needs_migration = looks_like_unmigrated_hub(node)
        || (node.role == Some(NodeRole::Hub) && node_key_missing(node));
    if needs_migration {
        ensure_hub_client_config(&loaded.paths.config_path)?;
        return load();
    }
    Ok(loaded)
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

    #[test]
    fn hub_startup_migration_adds_role_and_key_preserving_existing_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "# 用户注释\n[watch]\ninterval_ms = 7000\n\n[node]\nid = \"hub-a\"\nlisten = \"0.0.0.0:7940\"\nnetwork_token = \"hub-token\"\n\n[[node.peers]]\nname = \"mac\"\nhub = \"hub-a\"\nnode_id = \"mac\"\nenabled = true\nsend_cookie = true\nallow_chrome = false\n";
        fs::write(&path, original).unwrap();
        ensure_hub_startup(&path).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.node.role, Some(NodeRole::Hub));
        assert_eq!(config.node.id.as_deref(), Some("hub-a"));
        assert_eq!(config.node.listen, "0.0.0.0:7940");
        assert_eq!(config.node.network_token, "hub-token");
        assert_eq!(config.node.peers.len(), 1);
        assert!(config.node.peers[0].send_cookie);
        let key = config.node.node_key.expect("应生成 node_key");
        assert_eq!(key.len(), 64);
        assert!(key.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(config.watch.interval_ms, 7000);
        assert!(text.contains("# 用户注释"), "应保留其他配置与注释");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // 幂等：再次迁移不改写内容。
        ensure_hub_startup(&path).unwrap();
        ensure_hub_client_config(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn hub_migrations_do_not_touch_node_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "[node]\nrole = \"node\"\nid = \"mac\"\nnode_key = \"node-key-0123456789abcdef0123456789abcdef\"\n\n[[node.hubs]]\nname = \"hub-a\"\naddress = \"203.0.113.10:7940\"\nnetwork_token = \"node-token\"\n";
        fs::write(&path, original).unwrap();
        ensure_hub_startup(&path).unwrap();
        ensure_hub_client_config(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);

        // 混合/旧测试配置（有 hubs 与 node_key、无 role）也不应被改写。
        let mixed = "[node]\nid = \"mac-1\"\nnetwork_token = \"secret\"\nnode_key = \"node-key-0123456789abcdef0123456789abcdef\"\n\n[[node.hubs]]\nname = \"win11\"\naddress = \"127.0.0.1:7940\"\nnetwork_token = \"secret\"\n";
        fs::write(&path, mixed).unwrap();
        ensure_hub_startup(&path).unwrap();
        ensure_hub_client_config(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), mixed);
    }

    #[test]
    fn hub_client_migration_distinguishes_legacy_hub_from_node_with_key() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_hub = dir.path().join("hub.toml");
        fs::write(&legacy_hub, "[node]\nid = \"hub-a\"\nnetwork_token = \"hub-token\"\n").unwrap();
        ensure_hub_client_config(&legacy_hub).unwrap();
        let text = fs::read_to_string(&legacy_hub).unwrap();
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.node.role, Some(NodeRole::Hub));
        assert_eq!(config.node.network_token, "hub-token");
        assert_eq!(config.node.node_key.as_deref().map(str::len), Some(64));
        // 客户端迁移后再次启动 hub 不应重新生成 key。
        ensure_hub_startup(&legacy_hub).unwrap();
        let again = Config::parse(&fs::read_to_string(&legacy_hub).unwrap()).unwrap();
        assert_eq!(again.node.node_key, config.node.node_key);

        // 有 node_key 但尚未添加 hub 的旧普通 node 配置不能被误判为 hub。
        let node = dir.path().join("node.toml");
        let original = "[node]\nid = \"mac\"\nnetwork_token = \"stale-token\"\nnode_key = \"node-key-0123456789abcdef0123456789abcdef\"\n";
        fs::write(&node, original).unwrap();
        ensure_hub_client_config(&node).unwrap();
        assert_eq!(fs::read_to_string(&node).unwrap(), original);
    }

    #[test]
    fn concurrent_hub_migrations_agree_on_single_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[node]\nid = \"hub-a\"\nlisten = \"0.0.0.0:7940\"\nnetwork_token = \"hub-token\"\n",
        )
        .unwrap();
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let p = path.clone();
                std::thread::spawn(move || {
                    ensure_hub_client_config(&p).unwrap();
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        ensure_hub_startup(&path).unwrap();
        let config = Config::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config.node.role, Some(NodeRole::Hub));
        assert_eq!(config.node.network_token, "hub-token");
        assert_eq!(config.node.node_key.as_deref().map(str::len), Some(64));
        let first_key = config.node.node_key;
        ensure_hub_startup(&path).unwrap();
        ensure_hub_client_config(&path).unwrap();
        let again = Config::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(again.node.node_key, first_key);
    }

    #[test]
    fn mixed_hub_shape_client_does_not_guess_but_hub_startup_completes_role() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let key = "k".repeat(64);
        let original = format!(
            "[node]\nid = \"hub-a\"\nlisten = \"0.0.0.0:7940\"\nnetwork_token = \"hub-token\"\nnode_key = \"{key}\"\n"
        );
        fs::write(&path, &original).unwrap();
        // 客户端路径无法区分“旧 hub”与“尚未添加 hub 的普通 node”，保持配置不变。
        ensure_hub_client_config(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        // 显式执行 hub 启动迁移时补齐 role 且保留原 node_key。
        ensure_hub_startup(&path).unwrap();
        let config = Config::parse(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config.node.role, Some(NodeRole::Hub));
        assert_eq!(config.node.node_key.as_deref(), Some(key.as_str()));
        assert_eq!(config.node.network_token, "hub-token");
    }
}
