//! Chrome 144+ 远程调试端点发现：读取 Chrome 写入用户数据目录的 `DevToolsActivePort`。
//!
//! 开启 `chrome://inspect#remote-debugging` 的「Allow remote debugging for this browser instance」后，
//! Chrome 不再提供 `GET /json/version`，只把调试端口与浏览器级 WebSocket 路径写入
//! `DevToolsActivePort`（两行：端口、`/devtools/browser/<uuid>`）。本模块在目标节点本机读取
//! 该文件，供节点网络把 WebSocket 端点路径返回给 `abw --remote` / `abw --node`。

use std::path::{Path, PathBuf};

/// 旧版 Chrome 调试发现文件名。
const DEVTOOLS_ACTIVE_PORT_FILE: &str = "DevToolsActivePort";
/// Chrome 浏览器级 WebSocket 路径前缀。
const BROWSER_WS_PREFIX: &str = "/devtools/browser/";
/// WebSocket 路径最大长度（Chrome 当前为固定 UUID 路径，留足余量）。
const MAX_WS_PATH_LEN: usize = 256;
/// 自定义 Chrome 用户数据目录覆盖（目录下直接包含 `DevToolsActivePort`）。
const USER_DATA_DIR_ENV: &str = "ABX_CHROME_USER_DATA_DIR";

/// 解析 `DevToolsActivePort` 文本，端口匹配时返回经过校验的浏览器级 WebSocket 路径。
///
/// 文件格式为两行：第一行端口号，第二行 `/devtools/browser/<id>`。格式不合法、端口不匹配
/// 或路径包含意外字符时返回 `None`（调用方回退旧版 `/json/version` 或报错）。
#[must_use]
pub fn parse_devtools_active_port(contents: &str, expected_port: u16) -> Option<String> {
    if expected_port == 0 {
        return None;
    }
    let mut lines = contents.lines().map(str::trim).filter(|line| !line.is_empty());
    let port = lines.next()?.parse::<u16>().ok()?;
    if port != expected_port {
        return None;
    }
    let path = lines.next()?;
    is_valid_browser_ws_path(path).then(|| path.to_string())
}

fn is_valid_browser_ws_path(path: &str) -> bool {
    if path.len() > MAX_WS_PATH_LEN {
        return false;
    }
    let Some(rest) = path.strip_prefix(BROWSER_WS_PREFIX) else {
        return false;
    };
    !rest.is_empty()
        && rest.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
}

/// 读取指定路径的 `DevToolsActivePort` 文件，返回匹配端口的 WebSocket 路径。
#[must_use]
pub fn read_devtools_ws_path(path: &Path, expected_port: u16) -> Option<String> {
    let contents = std::fs::read_to_string(path).ok()?;
    parse_devtools_active_port(&contents, expected_port)
}

/// 查找本机 Chrome 用户数据目录（按优先级去重），返回候选 `DevToolsActivePort` 文件路径。
fn candidate_devtools_active_port_paths<F>(home: Option<&Path>, get_env: F) -> Vec<PathBuf>
where
    F: Fn(&str) -> Option<String>,
{
    let lookup = |name: &str| get_env(name).filter(|value| !value.trim().is_empty());
    let mut dirs = Vec::new();
    if let Some(custom) = lookup(USER_DATA_DIR_ENV) {
        dirs.push(PathBuf::from(custom));
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = home {
        let base = home.join("Library").join("Application Support");
        dirs.push(base.join("Google").join("Chrome"));
        dirs.push(base.join("Google").join("Chrome Beta"));
        dirs.push(base.join("Google").join("Chrome Canary"));
        dirs.push(base.join("Chromium"));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(home) = home {
        let config_root =
            lookup("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
        dirs.push(config_root.join("google-chrome"));
        dirs.push(config_root.join("google-chrome-beta"));
        dirs.push(config_root.join("google-chrome-unstable"));
        dirs.push(config_root.join("chromium"));
        dirs.push(home.join("snap").join("chromium").join("common").join("chromium"));
    }
    #[cfg(windows)]
    {
        let local = lookup("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| home.map(|home| home.join("AppData").join("Local")));
        if let Some(local) = local {
            dirs.push(local.join("Google").join("Chrome").join("User Data"));
            dirs.push(local.join("Google").join("Chrome Beta").join("User Data"));
            dirs.push(local.join("Google").join("Chrome SxS").join("User Data"));
            dirs.push(local.join("Chromium").join("User Data"));
        }
    }
    let mut paths = Vec::new();
    for dir in dirs {
        let path = dir.join(DEVTOOLS_ACTIVE_PORT_FILE);
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// 在当前节点查找与 `expected_port` 匹配的 Chrome `DevToolsActivePort` WebSocket 路径。
///
/// 查找顺序：`ABX_CHROME_USER_DATA_DIR`（若设置，目录下直接放 `DevToolsActivePort`），
/// 然后是当前平台常见 Chrome/Chromium 默认用户数据目录。文件不存在、端口不匹配或格式
/// 不合法时返回 `None`。
#[must_use]
pub fn devtools_ws_path(expected_port: u16) -> Option<String> {
    if expected_port == 0 {
        return None;
    }
    let home = crate::config::home_dir().ok();
    let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    candidate_devtools_active_port_paths(home.as_deref(), |key| env.get(key).cloned())
        .into_iter()
        .find_map(|path| read_devtools_ws_path(&path, expected_port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_matching_devtools_active_port() {
        let path = parse_devtools_active_port(
            "9222\n/devtools/browser/6e467d21-dae5-4d85-88a2-d660b5f12760\n",
            9222,
        );
        assert_eq!(path.as_deref(), Some("/devtools/browser/6e467d21-dae5-4d85-88a2-d660b5f12760"));
    }

    #[test]
    fn rejects_port_mismatch_or_bad_path() {
        assert!(parse_devtools_active_port("9222\n/devtools/browser/x\n", 9333).is_none());
        assert!(parse_devtools_active_port("9222\n/json/version\n", 9222).is_none());
        assert!(parse_devtools_active_port("9222\n/devtools/browser/\n", 9222).is_none());
        assert!(parse_devtools_active_port("9222\n/devtools/browser/ok?x=1\n", 9222).is_none());
        assert!(parse_devtools_active_port("9222 \n /devtools/browser/x \n", 9222).is_some());
        assert!(parse_devtools_active_port("", 9222).is_none());
        assert!(parse_devtools_active_port("9222\n/devtools/browser/x\n", 0).is_none());
    }

    #[test]
    fn reads_path_from_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DEVTOOLS_ACTIVE_PORT_FILE);
        std::fs::write(&path, "9333\n/devtools/browser/abc-123\n").unwrap();
        assert_eq!(
            read_devtools_ws_path(&path, 9333).as_deref(),
            Some("/devtools/browser/abc-123")
        );
        assert!(read_devtools_ws_path(&path, 9222).is_none());
        assert!(read_devtools_ws_path(&dir.path().join("missing"), 9333).is_none());
    }

    #[test]
    fn custom_user_data_dir_takes_priority() {
        let home = Path::new("/home/tester");
        let paths = candidate_devtools_active_port_paths(Some(home), |key| match key {
            "ABX_CHROME_USER_DATA_DIR" => Some("/custom/chrome".to_string()),
            _ => None,
        });
        assert_eq!(paths[0], PathBuf::from("/custom/chrome").join(DEVTOOLS_ACTIVE_PORT_FILE));
        assert!(paths.len() > 1);
    }
}
