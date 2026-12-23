//! 默认路径计算（纯逻辑，不做任何 IO）：环境变量可覆盖，否则落到 XDG 风格默认值。

use std::path::{Path, PathBuf};

/// 解析好的路径集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// 用户主目录。
    pub home: PathBuf,
    /// 配置文件路径（`ABX_CONFIG` 覆盖）。
    pub config_path: PathBuf,
    /// 缓存目录（`ABX_CACHE_DIR` 覆盖，默认 `~/.cache/abx`）。
    pub cache_dir: PathBuf,
    /// 数据目录（`ABX_DATA_DIR` 覆盖，默认 `~/.local/share/abx`）。
    pub data_dir: PathBuf,
    /// storageState 路径（`ABX_STATE_PATH` 覆盖，默认 `<cache_dir>/state.json`）。
    pub state_path: PathBuf,
    /// agentcookie sidecar 路径（`ABX_SIDECAR_DB` 覆盖，默认 `~/.agentcookie/cookies-plain.db`）。
    pub sidecar_db: PathBuf,
}

impl Paths {
    /// 根据主目录与环境变量查找函数计算路径。
    ///
    /// 这里只处理环境变量与默认值；配置文件里的覆盖项由调用方继续合并。
    #[must_use]
    pub fn resolve<F>(home: &Path, get_env: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let lookup = |name: &str| get_env(name).filter(|v| !v.is_empty());
        let cache_dir =
            lookup("ABX_CACHE_DIR").map_or_else(|| home.join(".cache").join("abx"), PathBuf::from);
        let data_dir = lookup("ABX_DATA_DIR")
            .map_or_else(|| home.join(".local").join("share").join("abx"), PathBuf::from);
        let config_path = lookup("ABX_CONFIG")
            .map_or_else(|| home.join(".config").join("abx").join("config.toml"), PathBuf::from);
        let state_path =
            lookup("ABX_STATE_PATH").map_or_else(|| cache_dir.join("state.json"), PathBuf::from);
        let sidecar_db = lookup("ABX_SIDECAR_DB")
            .map_or_else(|| home.join(".agentcookie").join("cookies-plain.db"), PathBuf::from);
        Self { home: home.to_path_buf(), config_path, cache_dir, data_dir, state_path, sidecar_db }
    }

    /// session 注册表路径：`<cache_dir>/sessions.json`。
    #[must_use]
    pub fn registry_path(&self) -> PathBuf {
        self.cache_dir.join("sessions.json")
    }

    /// 托管二进制目录：`<data_dir>/bin`。
    #[must_use]
    pub fn bin_dir(&self) -> PathBuf {
        self.data_dir.join("bin")
    }

    /// hub 节点审批注册表路径：`<data_dir>/hub-nodes.json`。
    #[must_use]
    pub fn hub_nodes_path(&self) -> PathBuf {
        self.data_dir.join("hub-nodes.json")
    }

    /// 节点托管 Chrome profile 根目录：`<data_dir>/profiles/node`。
    #[must_use]
    pub fn node_profiles_dir(&self) -> PathBuf {
        self.data_dir.join("profiles").join("node")
    }

    /// 指定节点的托管 Chrome profile 目录：`<data_dir>/profiles/node/<uid>`。
    #[must_use]
    pub fn node_profile_dir(&self, uid: &str) -> PathBuf {
        self.node_profiles_dir().join(uid)
    }
}

/// 展开路径开头的 `~` 为给定主目录。
#[must_use]
pub fn expand_tilde(path: &Path, home: &Path) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~") {
        if rest.as_os_str().is_empty() { home.to_path_buf() } else { home.join(rest) }
    } else {
        path.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn home() -> PathBuf {
        PathBuf::from("/home/tester")
    }

    #[test]
    fn defaults_follow_xdg_layout() {
        let paths = Paths::resolve(&home(), |_| None);
        assert_eq!(paths.config_path, PathBuf::from("/home/tester/.config/abx/config.toml"));
        assert_eq!(paths.cache_dir, PathBuf::from("/home/tester/.cache/abx"));
        assert_eq!(paths.data_dir, PathBuf::from("/home/tester/.local/share/abx"));
        assert_eq!(paths.state_path, PathBuf::from("/home/tester/.cache/abx/state.json"));
        assert_eq!(paths.sidecar_db, PathBuf::from("/home/tester/.agentcookie/cookies-plain.db"));
        assert_eq!(paths.registry_path(), PathBuf::from("/home/tester/.cache/abx/sessions.json"));
        assert_eq!(paths.bin_dir(), PathBuf::from("/home/tester/.local/share/abx/bin"));
        assert_eq!(
            paths.hub_nodes_path(),
            PathBuf::from("/home/tester/.local/share/abx/hub-nodes.json")
        );
        assert_eq!(
            paths.node_profiles_dir(),
            PathBuf::from("/home/tester/.local/share/abx/profiles/node")
        );
        assert_eq!(
            paths.node_profile_dir("mac-1"),
            PathBuf::from("/home/tester/.local/share/abx/profiles/node/mac-1")
        );
    }

    #[test]
    fn env_overrides_paths() {
        let env: BTreeMap<&str, &str> = [
            ("ABX_CONFIG", "/etc/abx.toml"),
            ("ABX_CACHE_DIR", "/var/abx/cache"),
            ("ABX_DATA_DIR", "/var/abx/data"),
            ("ABX_SIDECAR_DB", "/data/cookies.db"),
        ]
        .into_iter()
        .collect();
        let paths = Paths::resolve(&home(), |k| env.get(k).map(|v| (*v).to_string()));
        assert_eq!(paths.config_path, PathBuf::from("/etc/abx.toml"));
        assert_eq!(paths.state_path, PathBuf::from("/var/abx/cache/state.json"));
        assert_eq!(paths.data_dir, PathBuf::from("/var/abx/data"));
        assert_eq!(paths.sidecar_db, PathBuf::from("/data/cookies.db"));
    }

    #[test]
    fn state_path_env_wins_over_cache_dir() {
        let paths = Paths::resolve(&home(), |k| match k {
            "ABX_CACHE_DIR" => Some("/var/abx/cache".to_string()),
            "ABX_STATE_PATH" => Some("/tmp/state.json".to_string()),
            _ => None,
        });
        assert_eq!(paths.state_path, PathBuf::from("/tmp/state.json"));
        assert_eq!(paths.cache_dir, PathBuf::from("/var/abx/cache"));
    }

    #[test]
    fn expands_tilde() {
        assert_eq!(expand_tilde(Path::new("~/x/y"), &home()), PathBuf::from("/home/tester/x/y"));
        assert_eq!(expand_tilde(Path::new("~"), &home()), home());
        assert_eq!(expand_tilde(Path::new("/abs/path"), &home()), PathBuf::from("/abs/path"));
    }
}
