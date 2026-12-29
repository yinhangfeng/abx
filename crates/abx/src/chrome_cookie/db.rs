//! 只读读取 macOS/Linux Chrome Default profile 的 Cookies SQLite 数据库。
//!
//! 已知限制：仅支持 `Default/Cookies` 路径；`immutable=1` 不读取 WAL 中尚未 checkpoint
//! 的数据（与上游 agentcookie 口径一致）。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};

use super::ChromePlatform;

/// macOS Chrome 默认 profile 的 Cookies 数据库相对路径。
const MACOS_CHROME_DB_REL: &str = "Library/Application Support/Google/Chrome/Default/Cookies";
/// Linux Chrome 默认 profile 在配置根目录下的相对路径。
const LINUX_CHROME_DB_IN_CONFIG: &str = "google-chrome/Default/Cookies";

/// 一条原始 Chrome Cookie 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RawCookie {
    pub host_key: String,
    pub name: String,
    pub encrypted_value: Vec<u8>,
    pub value: String,
    pub path: String,
    pub expires_utc: i64,
    pub has_expires: bool,
    pub is_secure: bool,
    pub is_httponly: bool,
    pub samesite: i64,
}

/// 解析指定平台的 Chrome Cookies 数据库路径。
///
/// Linux 按 XDG 规范优先使用绝对路径 `XDG_CONFIG_HOME`，未设置或非绝对路径时回落到
/// `~/.config`；macOS 路径不受影响。
#[must_use]
pub fn chrome_cookies_path_for(home: &Path, platform: ChromePlatform) -> PathBuf {
    let xdg_config_home = if platform == ChromePlatform::Linux {
        normalize_xdg_config_home(std::env::var_os("XDG_CONFIG_HOME"))
    } else {
        None
    };
    chrome_cookies_path_for_with_xdg(home, platform, xdg_config_home.as_deref())
}

fn chrome_cookies_path_for_with_xdg(
    home: &Path,
    platform: ChromePlatform,
    xdg_config_home: Option<&Path>,
) -> PathBuf {
    match platform {
        ChromePlatform::MacOs => home.join(MACOS_CHROME_DB_REL),
        ChromePlatform::Linux => {
            let config_root =
                xdg_config_home.map_or_else(|| home.join(".config"), Path::to_path_buf);
            config_root.join(LINUX_CHROME_DB_IN_CONFIG)
        }
    }
}

fn normalize_xdg_config_home(value: Option<OsString>) -> Option<PathBuf> {
    let path = PathBuf::from(value?);
    (!path.as_os_str().is_empty() && path.is_absolute()).then_some(path)
}

/// 解析当前平台的 Chrome Cookies 数据库路径。
#[must_use]
pub fn chrome_cookies_path(home: &Path) -> PathBuf {
    chrome_cookies_path_for(home, ChromePlatform::current())
}

/// 读取全部 Cookie 行（只读 + immutable，不阻塞运行中的 Chrome）。
///
/// # Errors
///
/// 数据库不存在、无法打开或表结构不兼容时返回错误。
pub(crate) fn read_raw_cookies(db_path: &Path) -> Result<Vec<RawCookie>> {
    let uri = sqlite_read_only_uri(db_path);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&uri, flags)
        .with_context(|| format!("打开 Chrome Cookies 数据库失败: {}", db_path.display()))?;
    let mut stmt = conn
        .prepare(
            "SELECT host_key, name, encrypted_value, value, path, expires_utc, \
             has_expires, is_secure, is_httponly, samesite FROM cookies",
        )
        .context("读取 Chrome Cookies 表结构失败")?;
    let rows = stmt
        .query_map([], |row| {
            Ok(RawCookie {
                host_key: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                encrypted_value: row.get::<_, Option<Vec<u8>>>(2)?.unwrap_or_default(),
                value: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                path: row.get::<_, Option<String>>(4)?.unwrap_or_else(|| "/".to_string()),
                expires_utc: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                has_expires: row.get::<_, Option<i64>>(6)?.unwrap_or(0) != 0,
                is_secure: row.get::<_, Option<i64>>(7)?.unwrap_or(0) != 0,
                is_httponly: row.get::<_, Option<i64>>(8)?.unwrap_or(0) != 0,
                samesite: row.get::<_, Option<i64>>(9)?.unwrap_or(-1),
            })
        })
        .context("查询 Chrome Cookies 失败")?;
    rows.collect::<rusqlite::Result<Vec<_>>>().context("读取 Chrome Cookies 行失败")
}

/// 构造 SQLite 只读 URI，对路径中非 URI 安全字符做 percent-encode。
fn sqlite_read_only_uri(path: &Path) -> String {
    use std::fmt::Write as _;

    let mut encoded = String::new();
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(&mut encoded, "%{byte:02X}");
        }
    }
    format!("file:{encoded}?mode=ro&immutable=1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_platform_specific_paths() {
        let home = Path::new("/home/tester");
        assert_eq!(
            chrome_cookies_path_for_with_xdg(home, ChromePlatform::MacOs, None),
            home.join("Library/Application Support/Google/Chrome/Default/Cookies")
        );
        assert_eq!(
            chrome_cookies_path_for_with_xdg(home, ChromePlatform::Linux, None),
            home.join(".config/google-chrome/Default/Cookies")
        );
    }

    #[test]
    fn linux_path_respects_absolute_xdg_config_home() {
        let home = Path::new("/home/tester");
        assert_eq!(
            chrome_cookies_path_for_with_xdg(
                home,
                ChromePlatform::Linux,
                Some(Path::new("/xdg/config"))
            ),
            PathBuf::from("/xdg/config/google-chrome/Default/Cookies")
        );
        assert_eq!(
            chrome_cookies_path_for_with_xdg(
                home,
                ChromePlatform::MacOs,
                Some(Path::new("/xdg/config"))
            ),
            home.join("Library/Application Support/Google/Chrome/Default/Cookies")
        );
        assert_eq!(
            normalize_xdg_config_home(Some(OsString::from("/xdg/config"))),
            Some(PathBuf::from("/xdg/config"))
        );
        assert_eq!(normalize_xdg_config_home(Some(OsString::from("relative"))), None);
        assert_eq!(normalize_xdg_config_home(Some(OsString::new())), None);
        assert_eq!(normalize_xdg_config_home(None), None);
    }

    #[test]
    fn sqlite_uri_encodes_spaces_and_query_chars() {
        let path = Path::new("/Users/a b/Chrome?x/Co#okies%1");
        let uri = sqlite_read_only_uri(path);
        assert_eq!(uri, "file:/Users/a%20b/Chrome%3Fx/Co%23okies%251?mode=ro&immutable=1");
    }

    #[test]
    fn missing_database_returns_error() {
        let home = tempfile::tempdir().unwrap();
        let db = chrome_cookies_path(home.path());
        let err = read_raw_cookies(&db).unwrap_err();
        assert!(format!("{err:#}").contains("Chrome Cookies"), "{err:#}");
    }

    #[test]
    fn nullable_columns_fall_back_to_defaults() {
        let home = tempfile::tempdir().unwrap();
        let db = chrome_cookies_path(home.path());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE cookies (
                    host_key TEXT, name TEXT, encrypted_value BLOB, value TEXT,
                    path TEXT, expires_utc INTEGER, has_expires INTEGER,
                    is_secure INTEGER, is_httponly INTEGER, samesite INTEGER
                );
                INSERT INTO cookies VALUES (NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);",
            )
            .unwrap();
        }
        let rows = read_raw_cookies(&db).unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert!(row.host_key.is_empty() && row.name.is_empty());
        assert!(row.encrypted_value.is_empty() && row.value.is_empty());
        assert_eq!(row.path, "/");
        assert_eq!(row.expires_utc, 0);
        assert!(!row.has_expires && !row.is_secure && !row.is_httponly);
        assert_eq!(row.samesite, -1);
    }
}
