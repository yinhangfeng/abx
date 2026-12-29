//! 内置 macOS/Linux Chrome Cookie 读取器：SQLite 只读 → 系统 keyring 取密钥 →
//! v10/v11 解密 → DBSC 过滤 → `ExportedCookie`。
//!
//! 不依赖 agentcookie 二进制，也不修改现有同步协议与 sidecar 格式。

pub mod crypto;
pub mod db;
pub mod dbsc;
pub mod keychain;
#[cfg(target_os = "linux")]
pub mod linux_keyring;

use std::path::Path;

use abx_core::state::CHROME_EPOCH_OFFSET_SECS;

use crate::cookie_sync::ExportedCookie;

use db::RawCookie;
#[cfg(target_os = "macos")]
use keychain::RealSecurityCli;
use keychain::{KeychainError, SecurityCli};

/// Chrome Cookie 读取器当前运行平台；同时决定数据库路径与解密参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromePlatform {
    /// macOS：Chrome 钥匙串 + PBKDF2 1003 次迭代 + 仅 `v10`。
    MacOs,
    /// Linux：Secret Service / `peanuts` + PBKDF2 1 次迭代 + `v10`/`v11`。
    Linux,
}

impl ChromePlatform {
    /// 当前编译目标对应的平台。
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") { Self::MacOs } else { Self::Linux }
    }
}

/// 一个可注入的 Chrome Safe Storage 密码/密钥材料来源。
pub trait SafeStorage {
    /// 读取 Chrome Safe Storage 原始密钥材料（macOS 为钥匙串密码，Linux 为 Secret Service secret）。
    ///
    /// # Errors
    ///
    /// 钥匙串/keyring 未授权、超时或条目不存在时返回错误。
    fn password(&self) -> Result<Vec<u8>, KeychainError>;
}

/// 生产实现（macOS）：通过 `/usr/bin/security` 读取密码。
pub struct SecurityCliSafeStorage<'a> {
    cli: &'a dyn SecurityCli,
}

impl<'a> SecurityCliSafeStorage<'a> {
    /// 使用给定的 `security` CLI 实现构造。
    #[must_use]
    pub const fn new(cli: &'a dyn SecurityCli) -> Self {
        Self { cli }
    }
}

impl SafeStorage for SecurityCliSafeStorage<'_> {
    fn password(&self) -> Result<Vec<u8>, KeychainError> {
        if !cfg!(target_os = "macos") {
            return Err(KeychainError::UnsupportedPlatform);
        }
        keychain::read_safe_storage_password(self.cli).map(String::into_bytes)
    }
}

/// 生产实现：按当前平台选择 macOS `security` 或 Linux Secret Service。
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemSafeStorage;

impl SafeStorage for SystemSafeStorage {
    fn password(&self) -> Result<Vec<u8>, KeychainError> {
        #[cfg(target_os = "macos")]
        {
            SecurityCliSafeStorage::new(&RealSecurityCli).password()
        }
        #[cfg(target_os = "linux")]
        {
            linux_keyring::read_chrome_safe_storage()
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err(KeychainError::UnsupportedPlatform)
        }
    }
}

/// 单条 Cookie 解密失败记录（不含 Cookie 值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookieDecryptFailure {
    /// Cookie host。
    pub host: String,
    /// Cookie 名。
    pub name: String,
    /// 底层解密错误。
    pub error: crypto::CryptoError,
}

/// 一次 Chrome Cookie 导出结果：可同步条目与被跳过的坏条目。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChromeCookieExport {
    /// 可同步的 Cookie。
    pub cookies: Vec<ExportedCookie>,
    /// 无法解密、已跳过的单条 Cookie（不影响其余条目导出）。
    pub failures: Vec<CookieDecryptFailure>,
}

/// Chrome Cookie 导出错误（数据库级或钥匙串级失败；单条解密失败记入导出结果）。
#[derive(Debug, thiserror::Error)]
pub enum ChromeCookieError {
    /// Chrome Cookies 数据库读取失败。
    #[error("读取 Chrome Cookies 数据库失败: {0}")]
    Database(String),
    /// 钥匙串访问失败。
    #[error("钥匙串/系统 keyring 访问失败: {0}")]
    Keychain(#[from] KeychainError),
}

/// 本机 Chrome Cookie 导出器。
pub struct ChromeCookieReader<'a> {
    home: &'a Path,
    storage: &'a dyn SafeStorage,
    platform: ChromePlatform,
}

impl<'a> ChromeCookieReader<'a> {
    /// 基于用户主目录与密码来源构造当前平台的导出器。
    #[must_use]
    pub const fn new(home: &'a Path, storage: &'a dyn SafeStorage) -> Self {
        Self::new_for_platform(home, storage, ChromePlatform::current())
    }

    /// 构造指定平台的导出器（测试用于在任意宿主上覆盖两套平台规则）。
    #[must_use]
    pub const fn new_for_platform(
        home: &'a Path,
        storage: &'a dyn SafeStorage,
        platform: ChromePlatform,
    ) -> Self {
        Self { home, storage, platform }
    }

    /// 读取本机 Chrome Default profile 的全部可同步 Cookie。
    ///
    /// 单条 Cookie 解密失败会记入 [`ChromeCookieExport::failures`] 并跳过，不阻断其余
    /// Cookie 的导出。Linux 下仅当数据库里出现 `v11` 密文时才访问 Secret Service，
    /// `v10`（basic store / `peanuts`）不需要 keyring。
    ///
    /// # Errors
    ///
    /// 数据库不存在/无法读取或钥匙串不可用时返回错误。
    pub fn export(&self) -> Result<ChromeCookieExport, ChromeCookieError> {
        let db_path = db::chrome_cookies_path_for(self.home, self.platform);
        let raw = db::read_raw_cookies(&db_path)
            .map_err(|err| ChromeCookieError::Database(format!("{err:#}")))?;
        let mac_key = if self.platform == ChromePlatform::MacOs {
            Some(crypto::derive_key(self.storage.password()?, self.platform))
        } else {
            None
        };
        let linux_v10_key = if self.platform == ChromePlatform::Linux {
            Some(crypto::derive_key(crypto::LINUX_V10_PASSWORD, self.platform))
        } else {
            None
        };
        let mut linux_v11_key: Option<[u8; 16]> = None;
        let mut cookies = Vec::with_capacity(raw.len());
        let mut failures = Vec::new();
        for mut cookie in raw {
            if dbsc::should_skip(&cookie.host_key, &cookie.name) {
                continue;
            }
            let value = if cookie.encrypted_value.is_empty() {
                std::mem::take(&mut cookie.value)
            } else {
                let decrypted = match self.platform {
                    ChromePlatform::MacOs => {
                        let key = mac_key.ok_or_else(|| {
                            ChromeCookieError::Database(
                                "内部错误：macOS 解密密钥未初始化".to_string(),
                            )
                        })?;
                        crypto::decrypt_cookie_value(
                            self.platform,
                            &key,
                            &cookie.encrypted_value,
                            &cookie.host_key,
                        )
                    }
                    ChromePlatform::Linux => match crypto::cookie_prefix(&cookie.encrypted_value) {
                        Some(crypto::CookiePrefix::V10) => {
                            let key = linux_v10_key.ok_or_else(|| {
                                ChromeCookieError::Database(
                                    "内部错误：Linux v10 解密密钥未初始化".to_string(),
                                )
                            })?;
                            crypto::decrypt_cookie_value(
                                self.platform,
                                &key,
                                &cookie.encrypted_value,
                                &cookie.host_key,
                            )
                        }
                        Some(crypto::CookiePrefix::V11) => {
                            let key = if let Some(key) = linux_v11_key {
                                key
                            } else {
                                let key =
                                    crypto::derive_key(self.storage.password()?, self.platform);
                                linux_v11_key = Some(key);
                                key
                            };
                            crypto::decrypt_cookie_value(
                                self.platform,
                                &key,
                                &cookie.encrypted_value,
                                &cookie.host_key,
                            )
                        }
                        None => Err(crypto::CryptoError::UnsupportedPrefix),
                    },
                };
                match decrypted {
                    Ok(value) => value,
                    Err(error) => {
                        failures.push(CookieDecryptFailure {
                            host: cookie.host_key,
                            name: cookie.name,
                            error,
                        });
                        continue;
                    }
                }
            };
            cookies.push(to_exported_cookie(cookie, value));
        }
        Ok(ChromeCookieExport { cookies, failures })
    }
}

fn to_exported_cookie(cookie: RawCookie, value: String) -> ExportedCookie {
    let expiration_date = expiration_date(&cookie);
    ExportedCookie {
        name: cookie.name,
        value,
        domain: cookie.host_key,
        path: cookie.path,
        secure: cookie.is_secure,
        http_only: cookie.is_httponly,
        same_site: Some(same_site_label(cookie.samesite).to_string()),
        expiration_date,
    }
}

const fn same_site_label(samesite: i64) -> &'static str {
    match samesite {
        0 => "none",
        1 => "lax",
        2 => "strict",
        _ => "unspecified",
    }
}

#[allow(clippy::cast_precision_loss, reason = "Chrome 到期时间以 Unix 秒 f64 输出")]
fn expiration_date(cookie: &RawCookie) -> Option<f64> {
    if !cookie.has_expires || cookie.expires_utc == 0 {
        return None;
    }
    let offset = i64::try_from(CHROME_EPOCH_OFFSET_SECS).unwrap_or(11_644_473_600);
    Some((cookie.expires_utc / 1_000_000 - offset) as f64)
}

#[cfg(test)]
mod tests {
    use rusqlite::{Connection, params};
    use std::cell::Cell;

    use super::*;
    use crate::chrome_cookie::crypto::{encrypt_v10, encrypt_v11};

    struct FixedStorage {
        password: Result<Vec<u8>, KeychainError>,
        called: Cell<bool>,
    }

    impl FixedStorage {
        fn new(password: &str) -> Self {
            Self { password: Ok(password.as_bytes().to_vec()), called: Cell::new(false) }
        }

        fn failing(error: KeychainError) -> Self {
            Self { password: Err(error), called: Cell::new(false) }
        }
    }

    impl SafeStorage for FixedStorage {
        fn password(&self) -> Result<Vec<u8>, KeychainError> {
            self.called.set(true);
            self.password.clone()
        }
    }

    fn setup_db(home: &Path) -> Connection {
        setup_db_for(home, ChromePlatform::MacOs)
    }

    fn setup_db_for(home: &Path, platform: ChromePlatform) -> Connection {
        let path = db::chrome_cookies_path_for(home, platform);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE cookies (
                host_key TEXT NOT NULL,
                name TEXT NOT NULL,
                value TEXT,
                encrypted_value BLOB,
                path TEXT,
                expires_utc INTEGER NOT NULL,
                has_expires INTEGER NOT NULL,
                is_secure INTEGER NOT NULL,
                is_httponly INTEGER NOT NULL,
                samesite INTEGER NOT NULL
            );",
        )
        .unwrap();
        conn
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_cookie(
        conn: &Connection,
        host: &str,
        name: &str,
        value: &str,
        encrypted: &[u8],
        path: &str,
        expires_utc: i64,
        has_expires: bool,
        secure: bool,
        http_only: bool,
        samesite: i64,
    ) {
        conn.execute(
            "INSERT INTO cookies (host_key, name, value, encrypted_value, path, expires_utc, \
             has_expires, is_secure, is_httponly, samesite) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                host,
                name,
                value,
                encrypted,
                path,
                expires_utc,
                i64::from(has_expires),
                i64::from(secure),
                i64::from(http_only),
                samesite,
            ],
        )
        .unwrap();
    }

    #[test]
    fn exports_decrypts_maps_and_filters_google_session_cookies() {
        let home = tempfile::tempdir().unwrap();
        let storage = FixedStorage::new("test-password");
        let platform = ChromePlatform::MacOs;
        let key = crypto::derive_key("test-password", platform);
        let offset = i64::try_from(CHROME_EPOCH_OFFSET_SECS).unwrap();
        let expires_micros = (1_900_000_000 + offset) * 1_000_000;
        {
            let conn = setup_db(home.path());
            let encrypted = encrypt_v10(&key, b"secret-value", Some(".example.com"));
            insert_cookie(
                &conn,
                ".example.com",
                "sid",
                "",
                &encrypted,
                "/app",
                expires_micros,
                true,
                true,
                true,
                1,
            );
            insert_cookie(
                &conn,
                ".example.com",
                "sess",
                "plain-session",
                &[],
                "/",
                0,
                false,
                false,
                false,
                0,
            );
            insert_cookie(
                &conn,
                ".example.com",
                "strict-cookie",
                "v2",
                &[],
                "/",
                0,
                false,
                false,
                false,
                2,
            );
            insert_cookie(
                &conn,
                ".example.com",
                "unknown-samesite",
                "v3",
                &[],
                "/",
                0,
                false,
                false,
                false,
                -1,
            );
            // Google session cookie 即使密文损坏也应先被过滤掉，不阻断其它 cookie 导出。
            insert_cookie(
                &conn,
                "accounts.google.com",
                "SID",
                "",
                b"v10broken",
                "/",
                0,
                false,
                true,
                true,
                2,
            );
        }

        let report =
            ChromeCookieReader::new_for_platform(home.path(), &storage, platform).export().unwrap();
        assert_eq!(report.failures, []);
        let cookies = report.cookies;
        assert_eq!(cookies.len(), 4);
        let sid = cookies.iter().find(|cookie| cookie.name == "sid").unwrap();
        assert_eq!(sid.value, "secret-value");
        assert_eq!(sid.domain, ".example.com");
        assert_eq!(sid.path, "/app");
        assert!(sid.secure && sid.http_only);
        assert_eq!(sid.same_site.as_deref(), Some("lax"));
        assert_eq!(sid.expiration_date, Some(1_900_000_000.0));

        let session = cookies.iter().find(|cookie| cookie.name == "sess").unwrap();
        assert_eq!(session.value, "plain-session");
        assert_eq!(session.same_site.as_deref(), Some("none"));
        assert_eq!(session.expiration_date, None);

        assert_eq!(
            cookies.iter().find(|c| c.name == "strict-cookie").unwrap().same_site.as_deref(),
            Some("strict")
        );
        assert_eq!(
            cookies.iter().find(|c| c.name == "unknown-samesite").unwrap().same_site.as_deref(),
            Some("unspecified")
        );
        assert!(storage.called.get());
    }

    #[test]
    fn linux_exports_v10_without_keyring_and_v11_with_keyring() {
        let home = tempfile::tempdir().unwrap();
        let v10_key = crypto::derive_key(crypto::LINUX_V10_PASSWORD, ChromePlatform::Linux);
        let v11_key = crypto::derive_key("linux-keyring-secret", ChromePlatform::Linux);
        {
            let conn = setup_db_for(home.path(), ChromePlatform::Linux);
            insert_cookie(
                &conn,
                ".example.com",
                "v10",
                "",
                &encrypt_v10(&v10_key, b"v10-value", Some(".example.com")),
                "/",
                0,
                false,
                false,
                false,
                1,
            );
            insert_cookie(
                &conn,
                ".example.com",
                "v11",
                "",
                &encrypt_v11(&v11_key, b"v11-value", Some(".example.com")),
                "/",
                0,
                false,
                false,
                false,
                1,
            );
        }

        let storage = FixedStorage::new("linux-keyring-secret");
        let report =
            ChromeCookieReader::new_for_platform(home.path(), &storage, ChromePlatform::Linux)
                .export()
                .unwrap();
        assert_eq!(report.failures, []);
        assert_eq!(report.cookies.len(), 2);
        assert_eq!(report.cookies.iter().find(|c| c.name == "v10").unwrap().value, "v10-value");
        assert_eq!(report.cookies.iter().find(|c| c.name == "v11").unwrap().value, "v11-value");
        assert!(storage.called.get());
    }

    #[test]
    fn linux_v10_only_does_not_access_keyring() {
        let home = tempfile::tempdir().unwrap();
        let key = crypto::derive_key(crypto::LINUX_V10_PASSWORD, ChromePlatform::Linux);
        {
            let conn = setup_db_for(home.path(), ChromePlatform::Linux);
            insert_cookie(
                &conn,
                ".example.com",
                "sid",
                "",
                &encrypt_v10(&key, b"v10-value", None),
                "/",
                0,
                false,
                false,
                false,
                1,
            );
        }
        let storage = FixedStorage::failing(KeychainError::Locked);
        let report =
            ChromeCookieReader::new_for_platform(home.path(), &storage, ChromePlatform::Linux)
                .export()
                .unwrap();
        assert_eq!(report.cookies.len(), 1);
        assert_eq!(report.cookies[0].value, "v10-value");
        assert!(!storage.called.get());
    }

    #[test]
    fn linux_v11_propagates_keyring_error_and_does_not_pause_v10() {
        let home = tempfile::tempdir().unwrap();
        let v11_key = crypto::derive_key("missing-secret", ChromePlatform::Linux);
        {
            let conn = setup_db_for(home.path(), ChromePlatform::Linux);
            insert_cookie(
                &conn,
                ".example.com",
                "sid",
                "",
                &encrypt_v11(&v11_key, b"v11-value", None),
                "/",
                0,
                false,
                false,
                false,
                1,
            );
        }
        let storage = FixedStorage::failing(KeychainError::Locked);
        let err =
            ChromeCookieReader::new_for_platform(home.path(), &storage, ChromePlatform::Linux)
                .export()
                .unwrap_err();
        assert!(matches!(err, ChromeCookieError::Keychain(KeychainError::Locked)));
        assert!(storage.called.get());
    }

    #[test]
    fn propagates_keychain_error_as_typed_source() {
        let home = tempfile::tempdir().unwrap();
        {
            let conn = setup_db(home.path());
            insert_cookie(&conn, ".example.com", "sid", "v", &[], "/", 0, false, false, false, 1);
        }
        let storage = FixedStorage::failing(KeychainError::Timeout);
        let err =
            ChromeCookieReader::new_for_platform(home.path(), &storage, ChromePlatform::MacOs)
                .export()
                .unwrap_err();
        assert!(matches!(err, ChromeCookieError::Keychain(KeychainError::Timeout)));
        let source = std::error::Error::source(&err).expect("应保留 KeychainError 错误源");
        let keychain = source.downcast_ref::<KeychainError>().expect("错误源应为 KeychainError");
        assert!(keychain.is_needs_authorization());
    }

    #[test]
    fn corrupt_ciphertext_is_skipped_without_blocking_other_cookies_or_leaking_value() {
        let home = tempfile::tempdir().unwrap();
        {
            let conn = setup_db(home.path());
            insert_cookie(
                &conn,
                ".example.com",
                "bad",
                "should-not-appear",
                b"v10\x00\x01",
                "/",
                0,
                false,
                false,
                false,
                1,
            );
            insert_cookie(
                &conn,
                ".example.com",
                "good",
                "plain-good",
                &[],
                "/",
                0,
                false,
                false,
                false,
                1,
            );
        }
        let storage = FixedStorage::new("test-password");
        let report =
            ChromeCookieReader::new_for_platform(home.path(), &storage, ChromePlatform::MacOs)
                .export()
                .unwrap();
        assert_eq!(report.cookies.len(), 1);
        assert_eq!(report.cookies[0].name, "good");
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].host, ".example.com");
        assert_eq!(report.failures[0].name, "bad");
        let debug = format!("{:?}", report.failures);
        assert!(debug.contains(".example.com") && debug.contains("bad"), "{debug}");
        assert!(!debug.contains("should-not-appear"), "{debug}");
    }

    #[test]
    fn empty_database_returns_empty_list() {
        let home = tempfile::tempdir().unwrap();
        {
            let _conn = setup_db(home.path());
        }
        let storage = FixedStorage::new("test-password");
        let report =
            ChromeCookieReader::new_for_platform(home.path(), &storage, ChromePlatform::MacOs)
                .export()
                .unwrap();
        assert_eq!(report.cookies.len(), 0);
        assert_eq!(report.failures, []);
    }

    #[test]
    fn missing_database_returns_database_error() {
        let home = tempfile::tempdir().unwrap();
        let storage = FixedStorage::new("test-password");
        let err =
            ChromeCookieReader::new_for_platform(home.path(), &storage, ChromePlatform::MacOs)
                .export()
                .unwrap_err();
        assert!(matches!(err, ChromeCookieError::Database(_)));
        assert!(!storage.called.get(), "数据库缺失时不应访问钥匙串");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn security_cli_storage_reports_unsupported_on_non_macos() {
        struct PanicCli;
        impl SecurityCli for PanicCli {
            fn run(
                &self,
                _args: &[&str],
                _timeout: std::time::Duration,
            ) -> Result<keychain::SecurityOutput, keychain::SecurityCliError> {
                panic!("非 macOS 不应调用 security");
            }
        }
        let cli = PanicCli;
        let storage = SecurityCliSafeStorage::new(&cli);
        assert_eq!(storage.password().unwrap_err(), KeychainError::UnsupportedPlatform);
    }
}
