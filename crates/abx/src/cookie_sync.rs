//! abx 原生 cookie 同步：source 用内置 Chrome Cookie 读取器（macOS/Linux）读取本机 cookie，
//! 通过 abx 节点网络加密推送到 sink；sink 按 source 保存独立 sidecar 并记录默认 source。

#[cfg(target_os = "macos")]
use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use abx_core::config::{COOKIE_SINK_PORT, Config, CookieSyncMode};
use abx_core::state::{CHROME_EPOCH_OFFSET_SECS, SidecarRow};
use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::collections::{BTreeMap, BTreeSet};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[cfg(test)]
use crate::chrome_cookie::ChromePlatform;
#[cfg(test)]
use crate::chrome_cookie::db::chrome_cookies_path;
use crate::chrome_cookie::keychain::KeychainError;
#[cfg(target_os = "macos")]
use crate::chrome_cookie::keychain::{RealSecurityCli, setup_partition_access};
use crate::chrome_cookie::{ChromeCookieReader, SafeStorage, SystemSafeStorage};
use crate::config::LoadedConfig;
use crate::sync::{unix_now, write_atomic};
use crate::system::System;

/// 原生 cookie 同步协议版本。
pub const COOKIE_SYNC_VERSION: u32 = 1;
/// 单次快照帧上限（明文 JSON，32 MiB）。
pub const MAX_COOKIE_FRAME_BYTES: usize = 32 * 1024 * 1024;
/// source 输出状态文件名（位于 `<cache_dir>`）。
pub const COOKIE_SOURCE_STATE_FILE: &str = "cookie-source-state.json";
/// sink 侧快照元数据文件名（位于 `~/.agentcookie/sources/<uid>/`）。
pub const COOKIE_SNAPSHOT_META_FILE: &str = "meta.json";
/// 钥匙串/系统 keyring 未授权时给用户的一次性授权提示。
#[cfg(target_os = "macos")]
pub const KEYCHAIN_AUTH_HINT: &str = "请在 macOS 终端运行 `abx cookie setup-keychain` 完成一次钥匙串授权（会提示输入登录密码），授权后后台会自动恢复同步";
/// Linux source 的 keyring 解锁/验证提示（v11 Cookie 依赖 Secret Service）。
#[cfg(target_os = "linux")]
pub const KEYCHAIN_AUTH_HINT: &str = "请在 Linux 桌面会话中解锁系统 keyring（v11 Cookie 需要 Secret Service，v10/basic 无需 keyring），解锁后后台会自动重试恢复；也可运行 `abx cookie setup-keychain` 立即验证导出";
/// 其它平台不支持 Chrome Cookie source。
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const KEYCHAIN_AUTH_HINT: &str = "当前平台不支持 Chrome Cookie source（仅支持 macOS/Linux）";
/// `needs_authorization` 状态下是否暂停后台导出：macOS 为避免反复触发系统授权弹窗而暂停；
/// Linux 读取不会弹 GUI，允许 baseline 周期重试，keyring 解锁后自动恢复。
#[must_use]
pub const fn pause_export_when_needs_authorization() -> bool {
    cfg!(target_os = "macos")
}

/// source 后台推送轮询间隔。
const PUSH_TIMEOUT: Duration = Duration::from_secs(20);
const SINK_IO_TIMEOUT: Duration = Duration::from_secs(20);

/// source 节点本机 Chrome Cookie 导出健康状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CookieSourceStateKind {
    /// 最近一次导出成功。
    Ok,
    /// 需要用户在交互终端完成一次钥匙串授权。
    NeedsAuthorization,
    /// 其它导出错误。
    Error,
}

impl CookieSourceStateKind {
    /// 稳定的状态字符串。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NeedsAuthorization => "needs_authorization",
            Self::Error => "error",
        }
    }
}

/// 持久化的 source 导出状态，供 `abx status` / `abx doctor` 与后台 worker 共用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieSourceState {
    /// 当前状态。
    pub status: CookieSourceStateKind,
    /// 本状态更新时间（Unix 秒）。
    pub updated_at: i64,
    /// 最近一次成功导出时间（Unix 秒）。
    #[serde(default)]
    pub last_success_at: Option<i64>,
    /// 最近一次错误摘要（已去除控制字符并限长，不含 Cookie 值）。
    #[serde(default)]
    pub last_error: Option<String>,
    /// 给用户的可操作提示。
    #[serde(default)]
    pub hint: Option<String>,
}

/// source 状态文件路径。
#[must_use]
pub fn cookie_source_state_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join(COOKIE_SOURCE_STATE_FILE)
}

/// 解析 source 状态文件内容；非法 JSON 返回 None。
#[must_use]
pub fn parse_cookie_source_state(text: &str) -> Option<CookieSourceState> {
    serde_json::from_str(text.trim()).ok()
}

/// 读取 source 状态；不存在或无法解析时返回 None。
#[must_use]
pub fn read_cookie_source_state(cache_dir: &Path) -> Option<CookieSourceState> {
    let text = std::fs::read_to_string(cookie_source_state_path(cache_dir)).ok()?;
    parse_cookie_source_state(&text)
}

/// 原子写入 source 状态（文件 0600、目录 0700）。
///
/// # Errors
///
/// 序列化或原子写文件失败时返回错误。
pub fn write_cookie_source_state(cache_dir: &Path, state: &CookieSourceState) -> Result<()> {
    let json = serde_json::to_string(state).context("序列化 cookie source 状态失败")?;
    write_atomic(&cookie_source_state_path(cache_dir), &format!("{json}\n"))
}

fn update_cookie_source_state(
    cache_dir: &Path,
    status: CookieSourceStateKind,
    last_error: Option<&str>,
    hint: Option<&str>,
) -> Result<()> {
    let state_path = cookie_source_state_path(cache_dir);
    let _lock = crate::lock::acquire_lock(&state_path, "cookie source state")?;
    let previous = read_cookie_source_state(cache_dir);
    let now = unix_now();
    let last_success_at = if status == CookieSourceStateKind::Ok {
        Some(now)
    } else {
        previous.and_then(|state| state.last_success_at)
    };
    let state = CookieSourceState {
        status,
        updated_at: now,
        last_success_at,
        last_error: last_error.map(sanitize_reader_stderr),
        hint: hint.map(str::to_string),
    };
    write_cookie_source_state(cache_dir, &state)
}

/// 记录一次成功导出，清除“需要授权”阻塞状态。
///
/// # Errors
///
/// 写状态文件失败时返回错误。
pub fn record_cookie_source_success(cache_dir: &Path) -> Result<()> {
    update_cookie_source_state(cache_dir, CookieSourceStateKind::Ok, None, None)
}

/// 记录一次普通导出错误。
///
/// # Errors
///
/// 写状态文件失败时返回错误。
pub fn record_cookie_source_error(cache_dir: &Path, error: &str) -> Result<()> {
    update_cookie_source_state(cache_dir, CookieSourceStateKind::Error, Some(error), None)
}

/// 记录钥匙串未授权并进入后台暂停态。
///
/// # Errors
///
/// 写状态文件失败时返回错误。
pub fn record_cookie_source_auth_required(cache_dir: &Path, error: &str) -> Result<()> {
    update_cookie_source_state(
        cache_dir,
        CookieSourceStateKind::NeedsAuthorization,
        Some(error),
        Some(KEYCHAIN_AUTH_HINT),
    )
}

/// 一条导出的 Chrome Cookie（字段与 Chromium 导出格式一致）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedCookie {
    /// Cookie 名。
    #[serde(default)]
    pub name: String,
    /// 明文值。
    #[serde(default)]
    pub value: String,
    /// `host_key`（domain cookie 以 `.` 开头）。
    #[serde(default)]
    pub domain: String,
    /// Cookie 路径。
    #[serde(default)]
    pub path: String,
    /// 是否 Secure。
    #[serde(default)]
    pub secure: bool,
    /// 是否 `HttpOnly`。
    #[serde(default)]
    pub http_only: bool,
    /// `SameSite` 文本（严格/宽松/无）。
    #[serde(default)]
    pub same_site: Option<String>,
    /// Unix 秒过期时间；会话 cookie 为 None。
    #[serde(default)]
    pub expiration_date: Option<f64>,
}

/// source → sink 的加密信封（作为长度前缀 JSON 传输）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieEnvelope {
    /// 协议版本。
    pub version: u32,
    /// 源节点稳定 uid（同时参与 MAC 认证）。
    pub source_id: String,
    /// 旧版 source 自报的显示名，用于把 sink 的默认 source 迁移到稳定 uid（可选，不参与 MAC）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_source_id: Option<String>,
    /// 16 字节随机 nonce 的 hex。
    pub nonce: String,
    /// 密文 hex。
    pub ciphertext: String,
    /// HMAC-SHA256 标签 hex。
    pub tag: String,
}

/// sink 对一次推送的应答。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SinkReply {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    default: bool,
    #[serde(default)]
    cookies: usize,
}

/// 节点网络 token 轮换后兼容调用：原生同步按每次推送实时读取配置中的 token，无旧共享密钥需要刷新。
///
/// # Errors
///
/// 配置读取/解析失败时返回错误。
pub fn refresh_cookie_sync(home: &Path, config_path: &Path) -> Result<bool> {
    let _ = home;
    let text = std::fs::read_to_string(config_path)
        .with_context(|| format!("读取配置文件失败: {}", config_path.display()))?;
    Config::parse(&text).map_err(|err| anyhow!("{err}（文件: {}）", config_path.display()))?;
    Ok(false)
}

/// 兼容旧调用签名。
///
/// # Errors
///
/// 同 [`refresh_cookie_sync`]。
pub fn refresh_cookie_sync_for_token(
    home: &Path,
    config_path: &Path,
    _network_token: &str,
) -> Result<bool> {
    refresh_cookie_sync(home, config_path)
}

/// 校验 source id（节点 id）可安全作为目录名，且不能是 `default` 或 `.`/`..`。
///
/// # Errors
///
/// 当 id 为空、超过 64 字符、包含 `[A-Za-z0-9_.-]` 之外的字符，或以 `.` 开头时返回错误。
pub fn validate_source_id(id: &str) -> Result<()> {
    let id = id.trim();
    if id.is_empty() || id.len() > 64 || id == "default" {
        return Err(anyhow!("无效的 cookie source id `{id}`"));
    }
    if !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || id.starts_with('.')
    {
        return Err(anyhow!("无效的 cookie source id `{id}`"));
    }
    Ok(())
}

/// sink 保存所有 source 的根目录：`<home>/.agentcookie/sources`。
#[must_use]
pub fn sources_dir(home: &Path) -> PathBuf {
    home.join(".agentcookie").join("sources")
}

/// 某个 source 的 sidecar SQLite 路径：`<home>/.agentcookie/sources/<source>/cookies-plain.db`。
#[must_use]
pub fn source_sidecar_path(home: &Path, source_id: &str) -> PathBuf {
    sources_dir(home).join(source_id).join("cookies-plain.db")
}

/// 默认 source 标记文件：`<home>/.agentcookie/sources/default`。
#[must_use]
pub fn default_source_path(home: &Path) -> PathBuf {
    sources_dir(home).join("default")
}

/// 读取默认 source；不存在或内容非法时返回 None。
#[must_use]
pub fn read_default_source(home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(default_source_path(home)).ok()?;
    let id = text.trim();
    validate_source_id(id).ok()?;
    Some(id.to_string())
}

/// 若尚无默认 source，则把首个连上/推送的 source 持久化为默认（返回 true 表示本次写入）。
///
/// # Errors
///
/// 创建目录或写标记文件失败时返回错误。
pub fn set_default_source_if_absent(home: &Path, source_id: &str) -> Result<bool> {
    validate_source_id(source_id)?;
    let dir = sources_dir(home);
    std::fs::create_dir_all(&dir).with_context(|| format!("创建目录失败: {}", dir.display()))?;
    restrict_dir(&dir);
    let path = default_source_path(home);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(mut file) => {
            use std::io::Write as _;
            file.write_all(format!("{source_id}\n").as_bytes())?;
            file.sync_all()?;
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(err).with_context(|| format!("写入默认 source 失败: {}", path.display())),
    }
}

/// 当默认 source 仍指向旧显示名时，跟随已认证的新 uid 推送迁移默认指针。
///
/// # Errors
///
/// 锁、创建目录或写标记文件失败时返回错误。
pub fn migrate_default_source(
    home: &Path,
    legacy_source_id: &str,
    source_id: &str,
) -> Result<bool> {
    validate_source_id(legacy_source_id)?;
    validate_source_id(source_id)?;
    if legacy_source_id == source_id {
        return Ok(false);
    }
    let dir = sources_dir(home);
    std::fs::create_dir_all(&dir).with_context(|| format!("创建目录失败: {}", dir.display()))?;
    restrict_dir(&dir);
    let path = default_source_path(home);
    let _lock = crate::lock::acquire_lock(&path, "default source")?;
    if read_default_source(home).as_deref() != Some(legacy_source_id) {
        return Ok(false);
    }
    let tmp = dir.join(format!(".default.tmp.{}", std::process::id()));
    {
        use std::io::Write as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .with_context(|| format!("写入默认 source 失败: {}", tmp.display()))?;
        file.write_all(format!("{source_id}\n").as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, &path)
        .with_context(|| format!("更新默认 source 失败: {}", path.display()))?;
    Ok(true)
}

/// 列出 sink 已收到快照的 source（按名字排序）。
#[must_use]
pub fn list_sources(home: &Path) -> Vec<String> {
    try_list_sources(home).unwrap_or_default()
}

/// 与 [`list_sources`] 相同，但把目录读取错误暴露给调用方（`abw cookie-sources` 需要区分
/// “还没有 source”和“读不到 source 目录”）。
///
/// # Errors
///
/// source 目录存在但无法读取时返回错误。
pub fn try_list_sources(home: &Path) -> Result<Vec<String>, String> {
    let dir = sources_dir(home);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("读取 cookie source 目录 {} 失败: {err}", dir.display())),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry
            .map_err(|err| format!("读取 cookie source 目录 {} 失败: {err}", dir.display()))?;
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if validate_source_id(&name).is_ok() && entry.path().join("cookies-plain.db").exists() {
            out.push(name);
        }
    }
    out.sort();
    Ok(out)
}

/// 读取默认 source；用于 `abx sync`/`watch`/`status`。
#[must_use]
pub fn default_source(loaded: &LoadedConfig) -> Option<String> {
    read_default_source(&loaded.paths.home)
}

fn effective_explicit_source(source: Option<&str>) -> Result<Option<String>> {
    match source.map(str::trim).filter(|v| !v.is_empty()) {
        Some(id) => {
            validate_source_id(id)?;
            Ok(Some(id.to_string()))
        }
        None => Ok(None),
    }
}

/// 计算某次操作使用的 sidecar 路径。
///
/// - 显式 `source`：`sources/<source>/cookies-plain.db`；
/// - 未指定且已有默认 source：`sources/<default>/cookies-plain.db`；
/// - 未指定且尚无默认 source：回退旧的 `sidecar_db` 配置（兼容手工 sidecar）。
///
/// # Errors
///
/// `source` 非法时返回错误。
pub fn resolve_sidecar_path(loaded: &LoadedConfig, source: Option<&str>) -> Result<PathBuf> {
    if let Some(id) = effective_explicit_source(source)? {
        return Ok(source_sidecar_path(&loaded.paths.home, &id));
    }
    if let Some(default) = default_source(loaded) {
        return Ok(source_sidecar_path(&loaded.paths.home, &default));
    }
    Ok(loaded.sidecar_db().to_path_buf())
}

/// 用于注册表归属比较的 source key：显式 source 永远返回其稳定 uid，不再受默认 source 指针影响；
/// 只有未显式指定 source 时才返回 `None`（旧默认 source / 手工 sidecar）。
///
/// # Errors
///
/// `source` 非法时返回错误。
pub fn normalized_source_key(
    _loaded: &LoadedConfig,
    source: Option<&str>,
) -> Result<Option<String>> {
    effective_explicit_source(source)
}

/// 计算某次操作使用的 state 路径：未指定 source 用配置的 `state_path`；显式 source 永远用
/// `<cache>/states/<id>.json`（即使该 uid 当前恰好是默认 source，也不与默认路径混用）。
///
/// # Errors
///
/// `source` 非法时返回错误。
pub fn resolve_state_path(loaded: &LoadedConfig, source: Option<&str>) -> Result<PathBuf> {
    match effective_explicit_source(source)? {
        None => Ok(loaded.state_path().to_path_buf()),
        Some(id) => Ok(loaded.paths.cache_dir.join("states").join(format!("{id}.json"))),
    }
}

/// 构造本次同步选项（sidecar 与 state 都按 source 解析）。
///
/// # Errors
///
/// `source` 非法时返回错误。
pub fn sync_options_for_source(
    loaded: &LoadedConfig,
    source: Option<&str>,
    force: bool,
) -> Result<crate::sync::SyncOptions> {
    Ok(crate::sync::SyncOptions {
        state_path: resolve_state_path(loaded, source)?,
        sidecar_db: resolve_sidecar_path(loaded, source)?,
        rules: loaded.rules.clone(),
        max_cookies: loaded.max_cookies,
        force,
        now_unix_secs: unix_now(),
    })
}

/// 把一条导出结果转换为 sidecar 行（保留 host-only/domain、Secure、
/// HttpOnly、SameSite 与过期时间）。
#[must_use]
pub fn exported_cookie_row(cookie: &ExportedCookie, now_unix_secs: i64) -> SidecarRow {
    let persistent = cookie.expiration_date.is_some();
    let expires_text = cookie
        .expiration_date
        .map_or(0, |secs| {
            #[allow(clippy::cast_possible_truncation)]
            let secs = secs.floor() as i128;
            (secs + CHROME_EPOCH_OFFSET_SECS) * 1_000_000
        })
        .to_string();
    let samesite = match cookie.same_site.as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("none" | "no_restriction") => 0,
        Some("lax") => 1,
        Some("strict") => 2,
        _ => -1,
    };
    let now_micros = (i128::from(now_unix_secs) + CHROME_EPOCH_OFFSET_SECS) * 1_000_000;
    SidecarRow {
        host_key: cookie.domain.clone(),
        name: cookie.name.clone(),
        value: cookie.value.clone(),
        path: if cookie.path.is_empty() { "/".to_string() } else { cookie.path.clone() },
        expires_utc: Some(expires_text),
        last_access_utc: Some(now_micros.to_string()),
        is_secure: cookie.secure,
        is_httponly: cookie.http_only,
        has_expires: persistent,
        is_persistent: persistent,
        samesite,
    }
}

/// 把导出的 cookie 写入某个 source 的 sidecar SQLite（原子替换，0600）。
///
/// # Errors
///
/// 创建目录、SQLite 写入或 rename 失败时返回错误。
pub fn write_source_sidecar(
    home: &Path,
    source_id: &str,
    cookies: &[ExportedCookie],
    now_unix_secs: i64,
) -> Result<PathBuf> {
    validate_source_id(source_id)?;
    let path = source_sidecar_path(home, source_id);
    // 跨进程串行化同一 source 的 sidecar 写入，避免并发推送后写覆盖先写。
    let _lock = crate::lock::acquire_lock(&path, "cookie sidecar")?;
    let dir = path.parent().context("sidecar 路径缺少父目录")?;
    std::fs::create_dir_all(dir).with_context(|| format!("创建目录失败: {}", dir.display()))?;
    restrict_dir(dir);
    let tmp = dir.join(format!(
        ".cookies-plain.db.tmp.{}.{}",
        std::process::id(),
        SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::remove_file(&tmp);
    let result = (|| -> Result<()> {
        let conn = Connection::open(&tmp)
            .with_context(|| format!("创建 sidecar 失败: {}", tmp.display()))?;
        conn.execute_batch(
            "CREATE TABLE cookies (
                creation_utc INTEGER, host_key TEXT, top_frame_site_key TEXT, name TEXT,
                value TEXT, encrypted_value BLOB, path TEXT, expires_utc INTEGER,
                is_secure INTEGER, is_httponly INTEGER, last_access_utc INTEGER,
                has_expires INTEGER, is_persistent INTEGER, priority INTEGER,
                samesite INTEGER, source_scheme INTEGER, source_port INTEGER,
                last_update_utc INTEGER, source_type INTEGER, has_cross_site_ancestor INTEGER
            );",
        )
        .context("创建 cookies 表失败")?;
        let now_micros_text =
            ((i128::from(now_unix_secs) + CHROME_EPOCH_OFFSET_SECS) * 1_000_000).to_string();
        for cookie in cookies {
            let row = exported_cookie_row(cookie, now_unix_secs);
            conn.execute(
                "INSERT INTO cookies (creation_utc, host_key, name, value, path, expires_utc, \
                 is_secure, is_httponly, last_access_utc, has_expires, is_persistent, samesite) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    now_micros_text,
                    row.host_key,
                    row.name,
                    row.value,
                    row.path,
                    row.expires_utc,
                    i64::from(row.is_secure),
                    i64::from(row.is_httponly),
                    row.last_access_utc,
                    i64::from(row.has_expires),
                    i64::from(row.is_persistent),
                    row.samesite,
                ],
            )
            .context("写入 sidecar cookie 失败")?;
        }
        drop(conn);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, &path)
            .with_context(|| format!("替换 sidecar 失败: {}", path.display()))?;
        let previous = read_snapshot_meta(home, source_id);
        let previous_hash = previous.map_or_else(String::new, |meta| meta.snapshot_hash);
        let meta = CookieSnapshotMeta {
            source_uid: source_id.to_string(),
            // 普通 push 不带 source 的导出时间；只有 pull 的 CookieRefreshOk 能给出精确值。
            generated_at: None,
            received_at: now_unix_secs,
            cookies: cookies.len(),
            snapshot_hash: previous_hash,
        };
        let _ = write_snapshot_meta(home, source_id, &meta);
        Ok(())
    })();
    if let Err(err) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(path)
}

/// sink 侧快照元数据：`generatedAt` 由 pull 精确写入，普通 push 只有 `receivedAt`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieSnapshotMeta {
    /// source 稳定 uid。
    pub source_uid: String,
    /// 快照生成时间（Unix 秒）；普通 push 缺省。
    #[serde(default)]
    pub generated_at: Option<i64>,
    /// sink 最近一次成功收到快照的时间（Unix 秒）。
    pub received_at: i64,
    /// 快照 cookie 条数。
    #[serde(default)]
    pub cookies: usize,
    /// 快照内容 hash（可选，便于诊断）。
    #[serde(default)]
    pub snapshot_hash: String,
}

/// 某个 source 的元数据路径。
#[must_use]
pub fn snapshot_meta_path(home: &Path, source_id: &str) -> PathBuf {
    source_sidecar_path(home, source_id).with_file_name(COOKIE_SNAPSHOT_META_FILE)
}

/// 读取某个 source 的快照元数据；不存在或非法时返回 None。
#[must_use]
pub fn read_snapshot_meta(home: &Path, source_id: &str) -> Option<CookieSnapshotMeta> {
    let text = std::fs::read_to_string(snapshot_meta_path(home, source_id)).ok()?;
    serde_json::from_str(text.trim()).ok()
}

/// 写入快照元数据（原子写、0600）。
///
/// # Errors
///
/// 序列化或原子写失败时返回错误。
pub fn write_snapshot_meta(home: &Path, source_id: &str, meta: &CookieSnapshotMeta) -> Result<()> {
    validate_source_id(source_id)?;
    let path = snapshot_meta_path(home, source_id);
    let dir = path.parent().context("meta 路径缺少父目录")?;
    std::fs::create_dir_all(dir).with_context(|| format!("创建目录失败: {}", dir.display()))?;
    restrict_dir(dir);
    let json = serde_json::to_string(meta).context("序列化 cookie meta 失败")?;
    write_atomic(&path, &format!("{json}\n"))
}

/// 把 pull 返回的精确生成时间补写进 meta；不存在时创建。
///
/// # Errors
///
/// 写 meta 失败时返回错误。
pub fn update_snapshot_meta_generated_at(
    home: &Path,
    source_id: &str,
    generated_at: i64,
    cookies: usize,
) -> Result<()> {
    let received_at = unix_now();
    let mut meta = read_snapshot_meta(home, source_id).unwrap_or(CookieSnapshotMeta {
        source_uid: source_id.to_string(),
        generated_at: None,
        received_at,
        cookies,
        snapshot_hash: String::new(),
    });
    meta.generated_at = Some(generated_at);
    meta.received_at = received_at;
    meta.cookies = cookies;
    write_snapshot_meta(home, source_id, &meta)
}

/// 读取默认 source 与磁盘上各 source 的摘要，供 `abx status` 展示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieSourceStatus {
    /// source 节点 id。
    pub id: String,
    /// 是否为默认 source。
    pub default: bool,
    /// 最后一次收到快照的时间（meta.receivedAt，回退文件 mtime）。
    pub updated_at: Option<i64>,
    /// pull 精确快照生成时间（普通 push 为空）。
    pub snapshot_at: Option<i64>,
    /// 快照 cookie 条数。
    pub cookies: Option<usize>,
    /// sidecar 文件路径。
    pub sidecar_db: PathBuf,
}

/// 列出所有 source（默认 source 排在最前）。
#[must_use]
pub fn collect_source_statuses(loaded: &LoadedConfig, sys: &dyn System) -> Vec<CookieSourceStatus> {
    try_collect_source_statuses(loaded, sys).unwrap_or_default()
}

/// 与 [`collect_source_statuses`] 相同，但把 source 目录读取错误暴露给调用方。
///
/// # Errors
///
/// source 目录存在但无法读取时返回错误。
pub fn try_collect_source_statuses(
    loaded: &LoadedConfig,
    sys: &dyn System,
) -> Result<Vec<CookieSourceStatus>, String> {
    let home = &loaded.paths.home;
    let default = default_source(loaded);
    let mut ids = try_list_sources(home)?;
    if let Some(default_id) = &default
        && !ids.contains(default_id)
    {
        ids.push(default_id.clone());
    }
    ids.sort_by(|a, b| {
        let a_def = default.as_deref() == Some(a.as_str());
        let b_def = default.as_deref() == Some(b.as_str());
        b_def.cmp(&a_def).then_with(|| a.cmp(b))
    });
    Ok(ids
        .into_iter()
        .map(|id| {
            let sidecar = source_sidecar_path(home, &id);
            let meta = read_snapshot_meta(home, &id);
            CookieSourceStatus {
                default: default.as_deref() == Some(id.as_str()),
                updated_at: meta
                    .as_ref()
                    .map(|meta| meta.received_at)
                    .or_else(|| sys.modified(&sidecar)),
                snapshot_at: meta.as_ref().and_then(|meta| meta.generated_at),
                cookies: meta.as_ref().map(|meta| meta.cookies),
                sidecar_db: sidecar,
                id,
            }
        })
        .collect())
}

fn restrict_dir(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = dir;
}

// ---------------------------------------------------------------------------
// 加密：SHA-256 CTR 样式密钥流 + HMAC-SHA256（encrypt-then-MAC）
// ---------------------------------------------------------------------------

fn sha256_bytes(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err(anyhow!("hex 长度非法"));
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let val = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    for pair in bytes.as_chunks::<2>().0 {
        let hi = val(pair[0]).ok_or_else(|| anyhow!("hex 字符非法"))?;
        let lo = val(pair[1]).ok_or_else(|| anyhow!("hex 字符非法"))?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn derive_key(token: &str, purpose: &[u8]) -> [u8; 32] {
    sha256_bytes(&[b"abx-cookie-sync-v1\0", purpose, b"\0", token.as_bytes()])
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&sha256_bytes(&[key]));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; 64];
    let mut outer_pad = [0x5cu8; 64];
    for i in 0..64 {
        inner_pad[i] ^= block[i];
        outer_pad[i] ^= block[i];
    }
    let inner_hash = sha256_bytes(&[&inner_pad, data]);
    sha256_bytes(&[&outer_pad, &inner_hash])
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn xor_keystream(enc_key: &[u8; 32], nonce: &[u8], input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut counter = 0u32;
    for chunk in input.chunks(32) {
        let block = sha256_bytes(&[enc_key, nonce, &counter.to_be_bytes()]);
        for (i, byte) in chunk.iter().enumerate() {
            out.push(byte ^ block[i]);
        }
        counter = counter.wrapping_add(1);
    }
    out
}

fn mac_data(source_id: &str, nonce: &[u8], ciphertext: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(source_id.len() + nonce.len() + ciphertext.len() + 16);
    data.extend_from_slice(b"abx-cookie-sync-v1\0");
    data.extend_from_slice(source_id.as_bytes());
    data.push(0);
    data.extend_from_slice(nonce);
    data.extend_from_slice(ciphertext);
    data
}

/// 使用节点网络 token 加密一份快照。
///
/// # Errors
///
/// 随机数生成失败时返回错误。
pub fn encrypt_snapshot(token: &str, source_id: &str, plaintext: &[u8]) -> Result<CookieEnvelope> {
    encrypt_snapshot_with_legacy(token, source_id, None, plaintext)
}

/// 同 [`encrypt_snapshot`]，并附带旧版显示名提示 sink 迁移默认 source。
///
/// # Errors
///
/// 随机数生成失败或 `source_id` 非法时返回错误。
pub fn encrypt_snapshot_with_legacy(
    token: &str,
    source_id: &str,
    legacy_source_id: Option<&str>,
    plaintext: &[u8],
) -> Result<CookieEnvelope> {
    validate_source_id(source_id)?;
    if token.trim().is_empty() {
        return Err(anyhow!("缺少用于加密 cookie 快照的网络 token"));
    }
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|err| anyhow!("生成 nonce 失败: {err}"))?;
    let enc_key = derive_key(token, b"enc");
    let mac_key = derive_key(token, b"mac");
    let ciphertext = xor_keystream(&enc_key, &nonce, plaintext);
    let tag = hmac_sha256(&mac_key, &mac_data(source_id, &nonce, &ciphertext));
    let legacy_source_id = legacy_source_id
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != source_id && validate_source_id(id).is_ok())
        .map(ToOwned::to_owned);
    Ok(CookieEnvelope {
        version: COOKIE_SYNC_VERSION,
        source_id: source_id.to_string(),
        legacy_source_id,
        nonce: hex_encode(&nonce),
        ciphertext: hex_encode(&ciphertext),
        tag: hex_encode(&tag),
    })
}

/// 尝试用任意一个候选 token 解密信封；全部失败时返回认证错误。
///
/// # Errors
///
/// 版本不支持、字段非法或所有 token 认证失败时返回错误。
pub fn decrypt_snapshot(
    tokens: &[String],
    envelope: &CookieEnvelope,
) -> Result<Vec<ExportedCookie>> {
    if envelope.version != COOKIE_SYNC_VERSION {
        return Err(anyhow!("不支持的 cookie 同步版本 {}", envelope.version));
    }
    validate_source_id(&envelope.source_id)?;
    let nonce = hex_decode(&envelope.nonce)?;
    if nonce.len() != 16 {
        return Err(anyhow!("nonce 长度非法"));
    }
    let ciphertext = hex_decode(&envelope.ciphertext)?;
    let tag = hex_decode(&envelope.tag)?;
    if tag.len() != 32 {
        return Err(anyhow!("认证标签长度非法"));
    }
    let data = mac_data(&envelope.source_id, &nonce, &ciphertext);
    let mut last_error = None;
    for token in tokens.iter().map(|t| t.trim()).filter(|t| !t.is_empty()) {
        let mac_key = derive_key(token, b"mac");
        let expected = hmac_sha256(&mac_key, &data);
        if !constant_time_eq(&expected, &tag) {
            last_error = Some("cookie 快照认证失败（token 不匹配或内容被篡改）");
            continue;
        }
        let enc_key = derive_key(token, b"enc");
        let plaintext = xor_keystream(&enc_key, &nonce, &ciphertext);
        let cookies: Vec<ExportedCookie> =
            serde_json::from_slice(&plaintext).context("解析 cookie 快照 JSON 失败")?;
        return Ok(cookies);
    }
    Err(anyhow!(last_error.unwrap_or("没有可用于解密 cookie 快照的 token")))
}

// ---------------------------------------------------------------------------
// 网络传输
// ---------------------------------------------------------------------------

async fn write_frame(stream: &mut TcpStream, payload: &[u8]) -> Result<()> {
    if payload.len() > MAX_COOKIE_FRAME_BYTES {
        return Err(anyhow!(
            "cookie 快照过大（{} 字节，上限 {} 字节）",
            payload.len(),
            MAX_COOKIE_FRAME_BYTES
        ));
    }
    let len = u32::try_from(payload.len()).map_err(|_| anyhow!("cookie 快照长度溢出"))?;
    stream.write_all(&len.to_be_bytes()).await.context("发送 cookie 快照长度失败")?;
    stream.write_all(payload).await.context("发送 cookie 快照失败")?;
    stream.flush().await.ok();
    Ok(())
}

async fn read_frame(stream: &mut TcpStream) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await.context("读取 cookie 请求长度失败")?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_COOKIE_FRAME_BYTES {
        return Err(anyhow!("cookie 请求长度非法: {len}"));
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await.context("读取 cookie 请求体失败")?;
    Ok(payload)
}

async fn read_reply_line(stream: &mut TcpStream) -> Result<String> {
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        stream.read_exact(&mut byte).await.context("读取 sink 应答失败")?;
        buf.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
        if buf.len() > 4096 {
            return Err(anyhow!("sink 应答过长"));
        }
    }
    String::from_utf8(buf).context("sink 应答不是 UTF-8")
}

/// 经节点网络把一份快照加密推送到目标 sink 的 9998 端口。
///
/// # Errors
///
/// 隧道建立、加密、网络 IO 或 sink 返回错误时返回错误。
pub async fn push_snapshot(
    hub_addr: SocketAddr,
    token: &str,
    target_node: &str,
    source_id: &str,
    cookies: &[ExportedCookie],
) -> Result<bool> {
    push_snapshot_to(hub_addr, token, target_node, COOKIE_SINK_PORT, source_id, cookies).await
}

/// 同 [`push_snapshot`]，但显式指定目标 sink 端口（供测试与自定义端口使用）。
///
/// # Errors
///
/// 同 [`push_snapshot`]。
pub async fn push_snapshot_to(
    hub_addr: SocketAddr,
    token: &str,
    target_node: &str,
    target_port: u16,
    source_id: &str,
    cookies: &[ExportedCookie],
) -> Result<bool> {
    push_snapshot_to_with_legacy(
        hub_addr,
        token,
        target_node,
        target_port,
        source_id,
        None,
        cookies,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn push_snapshot_to_with_legacy(
    hub_addr: SocketAddr,
    token: &str,
    target_node: &str,
    target_port: u16,
    source_id: &str,
    legacy_source_id: Option<&str>,
    cookies: &[ExportedCookie],
) -> Result<bool> {
    let plaintext = serde_json::to_vec(cookies).context("序列化 cookie 快照失败")?;
    let envelope = encrypt_snapshot_with_legacy(token, source_id, legacy_source_id, &plaintext)?;
    let payload = serde_json::to_vec(&envelope).context("序列化 cookie 信封失败")?;
    let mut stream = tokio::time::timeout(
        PUSH_TIMEOUT,
        crate::tunnel::open_tunnel(hub_addr, token, target_node, target_port),
    )
    .await
    .context("打开 cookie 同步隧道超时")??;
    tokio::time::timeout(PUSH_TIMEOUT, async {
        write_frame(&mut stream, &payload).await?;
        let reply_line = read_reply_line(&mut stream).await?;
        let reply: SinkReply =
            serde_json::from_str(reply_line.trim()).context("解析 sink 应答失败")?;
        if reply.ok {
            Ok(reply.default)
        } else {
            Err(anyhow!(
                "sink 拒绝 cookie 快照: {}",
                reply.error.unwrap_or_else(|| "未知错误".to_string())
            ))
        }
    })
    .await
    .context("cookie 快照推送超时")?
}

/// 本地 sink 服务：接受经节点隧道到达的加密快照并写 per-source sidecar。
///
/// `config_path` 存在时每次请求实时读取配置中的 token（支持 token 轮换）；否则使用 `fixed_tokens`。
pub async fn serve_cookie_sink(
    listener: TcpListener,
    home: PathBuf,
    config_path: Option<PathBuf>,
    fixed_tokens: Vec<String>,
) {
    loop {
        match listener.accept().await {
            Ok((stream, _peer)) => {
                let home = home.clone();
                let config_path = config_path.clone();
                let fixed_tokens = fixed_tokens.clone();
                tokio::spawn(async move {
                    if let Err(err) =
                        handle_sink_connection(stream, &home, config_path.as_deref(), &fixed_tokens)
                            .await
                    {
                        crate::tunnel::log("cookie-sink", &format!("处理推送失败: {err:#}"));
                    }
                });
            }
            Err(err) => {
                crate::tunnel::log("cookie-sink", &format!("accept 失败: {err}"));
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
}

async fn handle_sink_connection(
    mut stream: TcpStream,
    home: &Path,
    config_path: Option<&Path>,
    fixed_tokens: &[String],
) -> Result<()> {
    let reply = tokio::time::timeout(SINK_IO_TIMEOUT, async {
        let payload = read_frame(&mut stream).await?;
        let envelope: CookieEnvelope =
            serde_json::from_slice(&payload).context("解析 cookie 信封 JSON 失败")?;
        let tokens = collect_decrypt_tokens(config_path, fixed_tokens);
        let cookies = decrypt_snapshot(&tokens, &envelope)?;
        let source_id = envelope.source_id.clone();
        // 信封由持有节点网络 token 的已批准节点发出；sink 侧不持有发送端节点身份，
        // 因此 source_id 以自报为准（见 ADR 0017/0018 信任模型），日志保留来源标识便于审计。
        let cookies_for_write = cookies.clone();
        let source_id_for_write = source_id.clone();
        let legacy_source_for_write = envelope.legacy_source_id.clone();
        let home_for_write = home.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let now = unix_now();
            write_source_sidecar(&home_for_write, &source_id_for_write, &cookies_for_write, now)?;
            set_default_source_if_absent(&home_for_write, &source_id_for_write)?;
            if let Some(legacy) = legacy_source_for_write.as_deref() {
                let _ = migrate_default_source(&home_for_write, legacy, &source_id_for_write);
            }
            Ok::<String, anyhow::Error>(source_id_for_write)
        })
        .await
        .context("写 sidecar 任务失败")??;
        crate::tunnel::log(
            "cookie-sink",
            &format!("已接收 source `{source_id}` 的 cookie 快照（{} 条）", cookies.len()),
        );
        let default = read_default_source(home).as_deref() == Some(envelope.source_id.as_str());
        Ok::<SinkReply, anyhow::Error>(SinkReply {
            ok: true,
            error: None,
            default,
            cookies: cookies.len(),
        })
    })
    .await
    .context("处理 cookie 推送超时")
    .and_then(|r| r)
    .unwrap_or_else(|err| SinkReply {
        ok: false,
        error: Some(format!("{err:#}")),
        default: false,
        cookies: 0,
    });
    let mut line = serde_json::to_string(&reply).context("序列化 sink 应答失败")?;
    line.push('\n');
    let _ = stream.write_all(line.as_bytes()).await;
    let _ = stream.shutdown().await;
    Ok(())
}

/// 裁剪错误摘要：去掉控制字符、压缩空白并限制长度，
/// 降低读取器错误文本夹带 Cookie 片段时随错误链外泄的风险。
fn sanitize_reader_stderr(raw: &str) -> String {
    let cleaned: String = raw.chars().map(|ch| if ch.is_control() { ' ' } else { ch }).collect();
    let compact = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = compact.chars().take(200).collect();
    if compact.chars().count() > 200 {
        out.push('…');
    }
    out
}

/// 判断导出错误是否因为钥匙串/系统 keyring 尚未授权（需要用户一次性交互授权）。
#[must_use]
pub fn is_keychain_auth_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause.downcast_ref::<KeychainError>().is_some_and(KeychainError::is_needs_authorization)
    })
}

fn collect_decrypt_tokens(config_path: Option<&Path>, fixed_tokens: &[String]) -> Vec<String> {
    if let Some(path) = config_path
        && let Ok(text) = std::fs::read_to_string(path)
        && let Ok(cfg) = Config::parse(&text)
    {
        let mut tokens: Vec<String> = Vec::new();
        let root = cfg.node.network_token.trim();
        if !root.is_empty() {
            tokens.push(root.to_string());
        }
        for hub in &cfg.node.hubs {
            let token = hub.network_token.trim();
            if !token.is_empty() && !tokens.iter().any(|t| t == token) {
                tokens.push(token.to_string());
            }
        }
        return tokens;
    }
    fixed_tokens.to_vec()
}

// ---------------------------------------------------------------------------
// source 后台 worker
// ---------------------------------------------------------------------------

#[cfg(test)]
#[derive(Default)]
struct SourceCache {
    last_export_mtime: Option<SystemTime>,
    last_snapshot: Option<Vec<ExportedCookie>>,
    last_snapshot_hash: String,
    pushed: BTreeMap<String, String>,
    retry_export: bool,
}

#[cfg(test)]
fn source_state_cache_dir(home: &Path) -> PathBuf {
    abx_core::paths::Paths::resolve(home, |key| std::env::var(key).ok()).cache_dir
}

#[cfg(test)]
#[expect(
    clippy::too_many_lines,
    reason = "历史轮询路径的回归测试仍覆盖 export/推送组合，保留一个 tick 便于断言"
)]
async fn source_worker_tick(
    home: &Path,
    config_path: &Path,
    cache: &mut SourceCache,
    mut export: impl AsyncFnMut(&Path) -> Result<Vec<ExportedCookie>>,
    mut push: impl AsyncFnMut(
        SocketAddr,
        &str,
        &str,
        &str,
        Option<&str>,
        &[ExportedCookie],
    ) -> Result<bool>,
) -> Result<()> {
    let text = std::fs::read_to_string(config_path)
        .with_context(|| format!("读取配置失败: {}", config_path.display()))?;
    let cfg = Config::parse(&text).map_err(|err| anyhow!("{err}"))?;
    // hub 是一等节点：没有 `[[node.hubs]]`，出站路由使用自身 self-uplink（回环控制面）。
    let hub_uplink = if cfg.node.role == Some(abx_core::config::NodeRole::Hub)
        && cfg.node.cookie_sync == CookieSyncMode::Source
    {
        let uplinks = crate::node_client::resolve_uplinks(&cfg.node)
            .map_err(|err| anyhow!("hub cookie source 路由解析失败: {err}"))?;
        uplinks.into_iter().next()
    } else {
        None
    };
    let targets: Vec<_> = cfg
        .node
        .peers
        .iter()
        .filter(|peer| peer.enabled && peer.send_cookie)
        .filter_map(|peer| {
            if let Some(uplink) = &hub_uplink {
                let token = uplink.token.trim();
                return (!token.is_empty()).then_some((
                    peer,
                    uplink.uid.clone(),
                    uplink.name.clone(),
                    uplink.address.clone(),
                    token.to_string(),
                ));
            }
            let hub = cfg.node.hub_for_peer(&peer.hub)?;
            let token = hub.network_token.trim();
            (!token.is_empty()).then_some((
                peer,
                hub.canonical_id().to_string(),
                hub.display_name().to_string(),
                hub.address.clone(),
                token.to_string(),
            ))
        })
        .collect();
    if cfg.node.cookie_sync != CookieSyncMode::Source || targets.is_empty() {
        // 无已授权且已入网的目标时，不访问 Chrome，也不保留上次导出的快照。
        *cache = SourceCache::default();
        return Ok(());
    }
    let SourceCache { last_export_mtime, last_snapshot, last_snapshot_hash, pushed, retry_export } =
        cache;
    let source_id = cfg
        .node
        .resolved_uid()
        .ok_or_else(|| anyhow!("节点缺少 uid，无法作为 cookie source 推送"))?;
    validate_source_id(&source_id)?;
    let cache_dir = source_state_cache_dir(home);
    if pause_export_when_needs_authorization()
        && read_cookie_source_state(&cache_dir)
            .is_some_and(|state| state.status == CookieSourceStateKind::NeedsAuthorization)
    {
        // macOS 钥匙串未授权时后台不调用 export，避免反复触发系统授权弹窗；
        // `abx cookie setup-keychain` 成功后会写回 ok 状态，下一轮自动恢复。
        // Linux 不暂停：keyring 解锁后由下一个 baseline/事件自动重试恢复。
        return Ok(());
    }
    let chrome_db = chrome_cookies_path(home);
    let chrome_mtime = std::fs::metadata(&chrome_db).and_then(|m| m.modified()).ok();
    let needs_export = *retry_export
        || (chrome_mtime.is_some() && *last_export_mtime != chrome_mtime)
        || last_snapshot.is_none();
    if needs_export {
        if chrome_mtime.is_none() && last_snapshot.is_none() {
            return Err(anyhow!("未找到 Chrome Cookies 数据库: {}", chrome_db.display()));
        }
        match export(home).await {
            Ok(cookies) => {
                let json = serde_json::to_vec(&cookies).context("序列化导出 cookie 失败")?;
                *last_snapshot_hash = hex_encode(&sha256_bytes(&[&json]));
                *last_snapshot = Some(cookies);
                *last_export_mtime = chrome_mtime;
                *retry_export = false;
            }
            Err(err) => {
                *retry_export = true;
                let message = format!("{err:#}");
                if is_keychain_auth_error(&err) {
                    let _ = record_cookie_source_auth_required(&cache_dir, &message);
                } else {
                    let _ = record_cookie_source_error(&cache_dir, &message);
                }
                return Err(err);
            }
        }
    }
    let Some(cookies) = last_snapshot.as_ref() else {
        return Ok(());
    };
    if cookies.is_empty() && last_snapshot_hash.is_empty() {
        return Ok(());
    }
    let mut seen_targets = BTreeSet::new();
    for (target, hub_uid, hub_name, hub_address, token) in targets {
        let target_key = target.name.clone();
        let target_identity = abx_core::config::peer_target_identity(target, &hub_uid).to_string();
        let signature = format!("{hub_address}|{token}|{target_identity}|{last_snapshot_hash}");
        seen_targets.insert(target_key.clone());
        if pushed.get(&target_key).map(String::as_str) == Some(signature.as_str()) {
            continue;
        }
        let hub_addr = match tokio::time::timeout(
            Duration::from_secs(5),
            crate::tunnel::resolve_socket_addr(&hub_address),
        )
        .await
        {
            Ok(Ok(addr)) => addr,
            Ok(Err(err)) => {
                crate::tunnel::log(
                    "cookie-source",
                    &format!(
                        "解析 hub `{hub_name}` 地址 `{hub_address}` 失败（跳过 `{}`，下轮重试）: {err:#}",
                        target.name
                    ),
                );
                continue;
            }
            Err(_) => {
                crate::tunnel::log(
                    "cookie-source",
                    &format!(
                        "解析 hub `{hub_name}` 地址 `{hub_address}` 超时（跳过 `{}`，下轮重试）",
                        target.name
                    ),
                );
                continue;
            }
        };
        let legacy_source_id =
            cfg.node.id.as_deref().map(str::trim).filter(|id| !id.is_empty() && *id != source_id);
        let result =
            push(hub_addr, &token, &target_identity, &source_id, legacy_source_id, cookies).await;
        match result {
            Ok(is_default) => {
                crate::tunnel::log(
                    "cookie-source",
                    &format!(
                        "已推送 {} 条 cookie → `{}`（{}@{hub_name}）{}",
                        cookies.len(),
                        target.name,
                        target_identity,
                        if is_default { "，sink 默认 source" } else { "" }
                    ),
                );
                pushed.insert(target_key, signature);
            }
            Err(err) => {
                pushed.remove(&target_key);
                crate::tunnel::log(
                    "cookie-source",
                    &format!(
                        "推送到 `{}`（{}@{hub_name}）失败: {err:#}",
                        target.name, target_identity
                    ),
                );
            }
        }
    }
    pushed.retain(|key, _| seen_targets.contains(key));
    Ok(())
}

/// 是否需要在首次启用 cookie 出站目标前自动触发一次 macOS 钥匙串授权。
///
/// 仅 source 节点且修改后确实存在 `enabled && send_cookie` 目标时触发；已有成功记录或
/// 普通导出错误不重复弹授权。状态文件缺失或上次为 `needs_authorization` 时返回 true。
#[must_use]
pub fn cookie_source_needs_setup(
    node: &abx_core::config::NodeConfig,
    state: Option<&CookieSourceState>,
) -> bool {
    if node.cookie_sync != CookieSyncMode::Source {
        return false;
    }
    if !node.peers.iter().any(|peer| peer.enabled && peer.send_cookie) {
        return false;
    }
    matches!(
        state.map(|state| state.status),
        None | Some(CookieSourceStateKind::NeedsAuthorization)
    )
}

/// 一次性完成钥匙串/系统 keyring 授权并验证导出，成功后写回 `ok` 状态解除后台暂停。
///
/// macOS 必须在交互终端输入登录密码；Linux 无需输入密码，只验证当前 keyring 可读并执行一次导出。
#[must_use]
pub fn setup_keychain_exit_code(paths: &abx_core::paths::Paths) -> u8 {
    #[cfg(target_os = "macos")]
    {
        let cli = RealSecurityCli;
        let mut prompt = || {
            rpassword::prompt_password("请输入 macOS 登录密码（仅用于本次钥匙串授权，不会保存）: ")
                .map_err(|err| err.to_string())
        };
        let mut setup = |password: &str| setup_partition_access(&cli, password);
        let mut verify = |home: &Path| export_local_cookies_blocking(home);
        setup_keychain_flow(
            paths,
            true,
            std::io::stdin().is_terminal(),
            &mut prompt,
            &mut setup,
            &mut verify,
        )
    }
    #[cfg(target_os = "linux")]
    {
        let mut verify = |home: &Path| export_local_cookies_blocking(home);
        setup_linux_keychain_flow(paths, &mut verify)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = paths;
        eprintln!("abx cookie setup-keychain: 仅支持 macOS/Linux（Chrome Cookie source 所在机器）");
        1
    }
}

#[cfg(any(target_os = "linux", test))]
fn setup_linux_keychain_flow(
    paths: &abx_core::paths::Paths,
    verify: &mut dyn FnMut(&Path) -> Result<Vec<ExportedCookie>>,
) -> u8 {
    match verify(&paths.home) {
        Ok(cookies) => {
            if let Err(err) = record_cookie_source_success(&paths.cache_dir) {
                eprintln!("abx cookie setup-keychain: 导出验证成功，但写入授权状态失败: {err:#}");
                return 1;
            }
            println!(
                "abx cookie setup-keychain: 已验证可读取 {} 条本机 Chrome Cookie（Linux 无需输入登录密码，v10/basic 不依赖 keyring）；后台导出会自动恢复。",
                cookies.len()
            );
            0
        }
        Err(err) => {
            let message = format!("{err:#}");
            let record = if is_keychain_auth_error(&err) {
                record_cookie_source_auth_required(&paths.cache_dir, &message)
            } else {
                record_cookie_source_error(&paths.cache_dir, &message)
            };
            if let Err(record_err) = record {
                eprintln!("abx cookie setup-keychain: 写入导出失败状态失败: {record_err:#}");
            }
            eprintln!("abx cookie setup-keychain: 导出验证失败: {message}");
            if is_keychain_auth_error(&err) {
                eprintln!(
                    "提示: 请确认已在 Linux 桌面会话登录并解锁系统 keyring（v11 Cookie 需要 Secret Service），然后重试。"
                );
            }
            1
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn setup_keychain_flow(
    paths: &abx_core::paths::Paths,
    platform_supported: bool,
    interactive: bool,
    prompt_password: &mut dyn FnMut() -> Result<String, String>,
    setup: &mut dyn FnMut(&str) -> Result<(), KeychainError>,
    verify: &mut dyn FnMut(&Path) -> Result<Vec<ExportedCookie>>,
) -> u8 {
    if !platform_supported {
        eprintln!("abx cookie setup-keychain: 仅支持 macOS/Linux（Chrome Cookie source 所在机器）");
        return 1;
    }
    if !interactive {
        eprintln!(
            "abx cookie setup-keychain: 必须在 macOS 交互终端运行（登录密码不会从参数或环境变量读取）"
        );
        return 2;
    }
    let password = match prompt_password() {
        Ok(password) => password,
        Err(err) => {
            eprintln!("abx cookie setup-keychain: 读取登录密码失败: {err}");
            return 1;
        }
    };
    if password.is_empty() {
        eprintln!("abx cookie setup-keychain: 登录密码不能为空");
        return 1;
    }
    if let Err(err) = setup(&password) {
        let err_text = err.to_string();
        let record = if err.is_needs_authorization() {
            record_cookie_source_auth_required(&paths.cache_dir, &err_text)
        } else {
            record_cookie_source_error(&paths.cache_dir, &err_text)
        };
        if let Err(record_err) = record {
            eprintln!("abx cookie setup-keychain: 写入授权失败状态失败: {record_err:#}");
        }
        let hint = if err.is_needs_authorization() {
            "；请确认已登录 macOS 图形会话并在终端重试"
        } else {
            ""
        };
        eprintln!("abx cookie setup-keychain: 钥匙串授权失败: {err}{hint}");
        return 1;
    }
    drop(password);
    match verify(&paths.home) {
        Ok(cookies) => {
            if let Err(err) = record_cookie_source_success(&paths.cache_dir) {
                eprintln!("abx cookie setup-keychain: 导出验证成功，但写入授权状态失败: {err:#}");
                return 1;
            }
            println!(
                "abx cookie setup-keychain: 钥匙串授权成功，已验证可读取 {} 条本机 Chrome Cookie；后台导出会自动恢复。",
                cookies.len()
            );
            0
        }
        Err(err) => {
            eprintln!("abx cookie setup-keychain: 授权命令已执行，但导出验证失败: {err:#}");
            eprintln!(
                "提示: 后台导出状态未恢复为 ok，请根据错误处理后重新运行 `abx cookie setup-keychain`。"
            );
            1
        }
    }
}

/// 同步调用内置 Chrome Cookie 读取器并记录 source 导出状态。
///
/// # Errors
///
/// Chrome Cookies 数据库读取/解密失败或钥匙串未授权时返回错误（同时写入状态文件）。
pub fn export_local_cookies_blocking(home: &Path) -> Result<Vec<ExportedCookie>> {
    let storage = SystemSafeStorage;
    export_local_cookies_blocking_with_storage(home, &storage)
}

pub(crate) fn export_local_cookies_blocking_with_storage(
    home: &Path,
    storage: &dyn SafeStorage,
) -> Result<Vec<ExportedCookie>> {
    let paths = abx_core::paths::Paths::resolve(home, |key| std::env::var(key).ok());
    match ChromeCookieReader::new(home, storage).export() {
        Ok(report) => {
            if !report.failures.is_empty() {
                let detail = report
                    .failures
                    .iter()
                    .map(|failure| {
                        format!("{} / {}: {}", failure.host, failure.name, failure.error)
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                crate::tunnel::log(
                    "cookie-source",
                    &format!(
                        "跳过 {} 条无法解密的 Chrome Cookie（不影响其余条目）: {detail}",
                        report.failures.len()
                    ),
                );
            }
            let _ = record_cookie_source_success(&paths.cache_dir);
            Ok(report.cookies)
        }
        Err(err) => {
            let err = anyhow::Error::new(err);
            let message = format!("{err:#}");
            if is_keychain_auth_error(&err) {
                let _ = record_cookie_source_auth_required(&paths.cache_dir, &message);
            } else {
                let _ = record_cookie_source_error(&paths.cache_dir, &message);
            }
            Err(err)
        }
    }
}

/// 异步包装内置 Chrome Cookie 导出（供 source worker 调用）。
///
/// # Errors
///
/// 同 [`export_local_cookies_blocking`]。
pub async fn export_local_cookies(home: &Path) -> Result<Vec<ExportedCookie>> {
    let home_owned = home.to_path_buf();
    tokio::task::spawn_blocking(move || export_local_cookies_blocking(&home_owned))
        .await
        .context("Chrome Cookie 导出任务失败")?
}

/// 是否配置了可用的 source 目标（供 init/status 提示）。
#[must_use]
pub fn enabled_target_count(node: &abx_core::config::NodeConfig) -> usize {
    node.peers.iter().filter(|peer| peer.enabled && peer.send_cookie).count()
}

/// 读取 sidecar 行用于测试（保持公开方便集成测试构造检查）。
///
/// # Errors
///
/// 同 [`crate::sync::read_sidecar`]。
pub fn read_source_rows(path: &Path) -> Result<Vec<SidecarRow>> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let mut stmt = conn.prepare(
        "SELECT host_key, name, value, path, CAST(expires_utc AS TEXT), \
         CAST(last_access_utc AS TEXT), is_secure, is_httponly, has_expires, \
         is_persistent, samesite FROM cookies",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(SidecarRow {
            host_key: row.get::<_, String>(0)?,
            name: row.get::<_, String>(1)?,
            value: row.get::<_, String>(2)?,
            path: row.get::<_, String>(3)?,
            expires_utc: row.get::<_, Option<String>>(4)?,
            last_access_utc: row.get::<_, Option<String>>(5)?,
            is_secure: row.get::<_, i64>(6)? != 0,
            is_httponly: row.get::<_, i64>(7)? != 0,
            has_expires: row.get::<_, i64>(8)? != 0,
            is_persistent: row.get::<_, i64>(9)? != 0,
            samesite: row.get::<_, i64>(10)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cookie() -> ExportedCookie {
        ExportedCookie {
            name: "sid".into(),
            value: "secret".into(),
            domain: ".example.com".into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            same_site: Some("Lax".into()),
            expiration_date: Some(1_900_000_000.0),
        }
    }

    #[tokio::test]
    async fn source_tick_only_dispatches_to_opted_in_enabled_peers() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        let db = chrome_cookies_path(home.path());
        let mut cache = SourceCache::default();
        // 前两轮没有 Chrome DB；后续仅用占位文件的 mtime，导出和网络均由 mock 替代。
        for (enabled, send_cookie, token, expected_calls) in [
            (true, false, "fixture", 0),
            (true, true, "", 0),
            (true, true, "fixture", 1),
            (true, true, "fixture", 0), // 无变更时去重
            (false, true, "fixture", 0),
            (true, true, "fixture", 1), // 重新授权后即使 mtime 不变也要重新导出
            (true, false, "fixture", 0),
        ] {
            let text = format!(
                "[node]\nid = 'source'\ncookie_sync = 'source'\n\
                 [[node.hubs]]\nname = 'lab'\naddress = '127.0.0.1:7940'\nnetwork_token = '{token}'\n\
                 [[node.peers]]\nname = 'lab'\nhub = 'lab'\nenabled = {enabled}\nsend_cookie = {send_cookie}\n"
            );
            std::fs::write(&config, text).unwrap();
            if expected_calls == 1 && !db.exists() {
                std::fs::create_dir_all(db.parent().unwrap()).unwrap();
                std::fs::write(&db, []).unwrap();
            }
            let (mut exports, mut pushes) = (0, 0);
            source_worker_tick(
                home.path(),
                &config,
                &mut cache,
                async |_| {
                    exports += 1;
                    Ok(vec![sample_cookie()])
                },
                async |_, _, target, source, _legacy, cookies| {
                    assert_eq!((target, source), ("lab", "source"));
                    assert_eq!(cookies, &[sample_cookie()]);
                    pushes += 1;
                    Ok(false)
                },
            )
            .await
            .unwrap();
            assert_eq!((exports, pushes), (expected_calls, expected_calls));
            if !enabled || !send_cookie || token.is_empty() {
                assert!(cache.last_snapshot.is_none() && cache.pushed.is_empty());
            }
        }
    }

    #[test]
    fn crypto_roundtrip_and_tamper_detection() {
        let plaintext = serde_json::to_vec(&vec![sample_cookie()]).unwrap();
        let env = encrypt_snapshot("tok-1", "mac-1", &plaintext).unwrap();
        let decrypted = decrypt_snapshot(&["tok-1".to_string()], &env).unwrap();
        assert_eq!(decrypted, vec![sample_cookie()]);

        assert!(decrypt_snapshot(&["tok-2".to_string()], &env).is_err());
        let mut tampered = env.clone();
        tampered.ciphertext.replace_range(0..2, "00");
        assert!(decrypt_snapshot(&["tok-1".to_string()], &tampered).is_err());
        let mut bad_source = env.clone();
        bad_source.source_id = "mac-2".into();
        assert!(decrypt_snapshot(&["tok-1".to_string()], &bad_source).is_err());
    }

    #[test]
    fn sidecar_write_and_read_roundtrip_preserves_cookie_fields() {
        let home = tempfile::tempdir().unwrap();
        let now = 1_800_000_000;
        write_source_sidecar(home.path(), "mac-1", &[sample_cookie()], now).unwrap();
        let path = source_sidecar_path(home.path(), "mac-1");
        assert!(path.exists());
        let rows = read_source_rows(&path).unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.host_key, ".example.com");
        assert_eq!(row.name, "sid");
        assert_eq!(row.value, "secret");
        assert!(row.is_secure && row.is_httponly && row.has_expires && row.is_persistent);
        assert_eq!(row.samesite, 1);
        let cookie = abx_core::state::row_to_state_cookie(row, now).unwrap();
        assert_eq!(cookie.expires, 1_900_000_000);
        assert_eq!(cookie.same_site, Some(abx_core::state::SameSite::Lax));

        // session cookie（无 expirationDate）
        let mut session = sample_cookie();
        session.expiration_date = None;
        write_source_sidecar(home.path(), "mac-1", &[session], now).unwrap();
        let rows = read_source_rows(&path).unwrap();
        assert!(!rows[0].has_expires && !rows[0].is_persistent);
        let cookie = abx_core::state::row_to_state_cookie(&rows[0], now).unwrap();
        assert_eq!(cookie.expires, -1);
        assert!(cookie.session);
    }

    #[test]
    fn first_source_becomes_default_and_other_sources_are_kept() {
        let home = tempfile::tempdir().unwrap();
        assert!(set_default_source_if_absent(home.path(), "mac-1").unwrap());
        assert!(!set_default_source_if_absent(home.path(), "mac-2").unwrap());
        assert_eq!(read_default_source(home.path()).as_deref(), Some("mac-1"));
        write_source_sidecar(home.path(), "mac-2", &[sample_cookie()], 100).unwrap();
        write_source_sidecar(home.path(), "mac-1", &[], 100).unwrap();
        assert_eq!(list_sources(home.path()), vec!["mac-1".to_string(), "mac-2".to_string()]);
        assert!(validate_source_id("../evil").is_err());
        assert!(validate_source_id("default").is_err());
        assert!(validate_source_id("").is_err());
    }

    #[test]
    fn legacy_display_default_source_migrates_to_uid() {
        let home = tempfile::tempdir().unwrap();
        assert!(set_default_source_if_absent(home.path(), "mac-1").unwrap());
        assert!(!migrate_default_source(home.path(), "mac-2", "u-new").unwrap());
        assert_eq!(read_default_source(home.path()).as_deref(), Some("mac-1"));
        assert!(migrate_default_source(home.path(), "mac-1", "u-new").unwrap());
        assert_eq!(read_default_source(home.path()).as_deref(), Some("u-new"));
        assert!(!migrate_default_source(home.path(), "mac-1", "u-other").unwrap());
    }

    #[tokio::test]
    async fn source_tick_pauses_on_keychain_auth_error_until_setup_succeeds() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        let db = chrome_cookies_path(home.path());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, []).unwrap();
        std::fs::write(
            &config,
            "[node]\nid = 'source'\ncookie_sync = 'source'\n\
             [[node.hubs]]\nname = 'lab'\naddress = '127.0.0.1:7940'\nnetwork_token = 'fixture'\n\
             [[node.peers]]\nname = 'lab'\nhub = 'lab'\nenabled = true\nsend_cookie = true\n",
        )
        .unwrap();
        let cache_dir = home.path().join(".cache/abx");
        let mut cache = SourceCache::default();
        let mut exports = 0usize;
        let mut pushes = 0usize;
        let err = source_worker_tick(
            home.path(),
            &config,
            &mut cache,
            async |_| {
                exports += 1;
                Err(anyhow::Error::new(KeychainError::Timeout))
            },
            async |_, _, _, _, _, _| {
                pushes += 1;
                Ok(false)
            },
        )
        .await
        .unwrap_err();
        assert!(is_keychain_auth_error(&err), "{err:#}");
        assert_eq!((exports, pushes), (1, 0));
        let state = read_cookie_source_state(&cache_dir).expect("应持久化授权暂停状态");
        assert_eq!(state.status, CookieSourceStateKind::NeedsAuthorization);
        assert!(state.hint.as_deref().unwrap_or_default().contains("abx cookie setup-keychain"));
        assert!(state.last_error.as_deref().unwrap_or_default().contains("Chrome Safe Storage"));

        if pause_export_when_needs_authorization() {
            // macOS：暂停后多轮 tick 不得再调用 export（避免反复触发钥匙串弹窗）。
            for _ in 0..2 {
                source_worker_tick(
                    home.path(),
                    &config,
                    &mut cache,
                    async |_| {
                        exports += 1;
                        Ok(vec![sample_cookie()])
                    },
                    async |_, _, _, _, _, _| {
                        pushes += 1;
                        Ok(false)
                    },
                )
                .await
                .unwrap();
            }
            assert_eq!((exports, pushes), (1, 0));
            assert_eq!(
                read_cookie_source_state(&cache_dir).unwrap().status,
                CookieSourceStateKind::NeedsAuthorization
            );
            // 模拟 `abx cookie setup-keychain` 授权成功写回 ok 后，下一轮自动恢复。
            record_cookie_source_success(&cache_dir).unwrap();
        } else {
            // Linux：needs_authorization 不暂停后台；下方 tick 会再次调用 export，生产路径
            // 的 `export_local_cookies_blocking_with_storage` 成功后自行写回 ok。
            record_cookie_source_success(&cache_dir).unwrap();
        }
        source_worker_tick(
            home.path(),
            &config,
            &mut cache,
            async |_| {
                exports += 1;
                Ok(vec![sample_cookie()])
            },
            async |_, _, _, _, _, cookies| {
                assert_eq!(cookies, &[sample_cookie()]);
                pushes += 1;
                Ok(false)
            },
        )
        .await
        .unwrap();
        assert_eq!((exports, pushes), (2, 1));
        assert_eq!(read_cookie_source_state(&cache_dir).unwrap().status, CookieSourceStateKind::Ok);
    }

    struct FixedStorage(Result<Vec<u8>, KeychainError>);

    impl SafeStorage for FixedStorage {
        fn password(&self) -> Result<Vec<u8>, KeychainError> {
            self.0.clone()
        }
    }

    fn write_encrypted_cookie_db(home: &Path, password: &str) {
        let platform = ChromePlatform::current();
        let db = chrome_cookies_path(home);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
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
        let key = crate::chrome_cookie::crypto::derive_key(password, platform);
        let encrypted = match platform {
            ChromePlatform::MacOs => {
                crate::chrome_cookie::crypto::encrypt_v10(&key, b"secret", Some(".example.com"))
            }
            ChromePlatform::Linux => {
                crate::chrome_cookie::crypto::encrypt_v11(&key, b"secret", Some(".example.com"))
            }
        };
        conn.execute(
            "INSERT INTO cookies (host_key, name, value, encrypted_value, path, expires_utc, \
             has_expires, is_secure, is_httponly, samesite) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                ".example.com",
                "sid",
                "",
                encrypted,
                "/",
                0_i64,
                0_i64,
                1_i64,
                1_i64,
                1_i64
            ],
        )
        .unwrap();
    }

    #[test]
    fn export_local_cookies_records_pause_and_recovers_with_builtin_reader() {
        let home = tempfile::tempdir().unwrap();
        write_encrypted_cookie_db(home.path(), "chrome-pw");
        let cache_dir = home.path().join(".cache/abx");

        let err = export_local_cookies_blocking_with_storage(
            home.path(),
            &FixedStorage(Err(KeychainError::Timeout)),
        )
        .unwrap_err();
        assert!(is_keychain_auth_error(&err), "{err:#}");
        let state = read_cookie_source_state(&cache_dir).unwrap();
        assert_eq!(state.status, CookieSourceStateKind::NeedsAuthorization);
        assert_eq!(state.hint.as_deref(), Some(KEYCHAIN_AUTH_HINT));
        assert!(KEYCHAIN_AUTH_HINT.contains("abx cookie setup-keychain"));
        assert!(state.last_error.as_deref().unwrap_or_default().contains("Chrome Safe Storage"));
        assert!(!state.last_error.as_deref().unwrap_or_default().contains("secret"));

        let exported = export_local_cookies_blocking_with_storage(
            home.path(),
            &FixedStorage(Ok(b"chrome-pw".to_vec())),
        )
        .unwrap();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].name, "sid");
        assert_eq!(exported[0].value, "secret");
        assert_eq!(exported[0].same_site.as_deref(), Some("lax"));
        assert_eq!(read_cookie_source_state(&cache_dir).unwrap().status, CookieSourceStateKind::Ok);
    }

    #[test]
    fn setup_keychain_flow_rejects_unsupported_platform_and_non_interactive() {
        let home = tempfile::tempdir().unwrap();
        let paths = abx_core::paths::Paths::resolve(home.path(), |_| None);
        let mut prompt_called = false;
        let exit = setup_keychain_flow(
            &paths,
            false,
            true,
            &mut || {
                prompt_called = true;
                Ok("pw".to_string())
            },
            &mut |_| panic!("不应调用钥匙串授权"),
            &mut |_| panic!("不应调用导出验证"),
        );
        assert_eq!(exit, 1);
        assert!(!prompt_called);

        let exit = setup_keychain_flow(
            &paths,
            true,
            false,
            &mut || {
                prompt_called = true;
                Ok("pw".to_string())
            },
            &mut |_| panic!("不应调用钥匙串授权"),
            &mut |_| panic!("不应调用导出验证"),
        );
        assert_eq!(exit, 2);
        assert!(!prompt_called);
        assert!(read_cookie_source_state(&paths.cache_dir).is_none());
    }

    #[test]
    fn setup_keychain_flow_rejects_prompt_error_and_empty_password() {
        let home = tempfile::tempdir().unwrap();
        let paths = abx_core::paths::Paths::resolve(home.path(), |_| None);
        let setup_called = std::cell::Cell::new(false);
        let mut setup = |_: &str| -> Result<(), KeychainError> {
            setup_called.set(true);
            Ok(())
        };
        let mut verify =
            |_: &Path| -> Result<Vec<ExportedCookie>> { panic!("不应调用导出验证") };
        let exit = setup_keychain_flow(
            &paths,
            true,
            true,
            &mut || Err("no tty".to_string()),
            &mut setup,
            &mut verify,
        );
        assert_eq!(exit, 1);
        assert!(!setup_called.get());

        let exit = setup_keychain_flow(
            &paths,
            true,
            true,
            &mut || Ok(String::new()),
            &mut setup,
            &mut verify,
        );
        assert_eq!(exit, 1);
        assert!(!setup_called.get());
        assert!(read_cookie_source_state(&paths.cache_dir).is_none());
    }

    #[test]
    fn setup_keychain_flow_records_authorization_or_error_state_on_setup_failure() {
        let home = tempfile::tempdir().unwrap();
        let paths = abx_core::paths::Paths::resolve(home.path(), |_| None);
        for (error, expected) in [
            (KeychainError::Locked, CookieSourceStateKind::NeedsAuthorization),
            (KeychainError::MissingItem, CookieSourceStateKind::Error),
        ] {
            let expected_text = error.to_string();
            let mut verify = |_: &Path| -> Result<Vec<ExportedCookie>> {
                panic!("setup 失败后不应调用导出验证")
            };
            let exit = setup_keychain_flow(
                &paths,
                true,
                true,
                &mut || Ok("login-pw".to_string()),
                &mut |password| {
                    assert_eq!(password, "login-pw");
                    Err(error.clone())
                },
                &mut verify,
            );
            assert_eq!(exit, 1);
            let state = read_cookie_source_state(&paths.cache_dir).unwrap();
            assert_eq!(state.status, expected);
            assert_eq!(state.last_error.as_deref(), Some(expected_text.as_str()));
            assert!(!state.last_error.as_deref().unwrap().contains("login-pw"));
            if expected == CookieSourceStateKind::NeedsAuthorization {
                assert_eq!(state.hint.as_deref(), Some(KEYCHAIN_AUTH_HINT));
            } else {
                assert!(state.hint.is_none());
            }
        }
    }

    #[test]
    fn setup_keychain_flow_returns_error_when_verification_fails_without_marking_ok() {
        let home = tempfile::tempdir().unwrap();
        let paths = abx_core::paths::Paths::resolve(home.path(), |_| None);
        record_cookie_source_auth_required(&paths.cache_dir, "still locked").unwrap();
        let mut verify = |_: &Path| -> Result<Vec<ExportedCookie>> {
            Err(anyhow::anyhow!("still cannot export"))
        };
        let exit = setup_keychain_flow(
            &paths,
            true,
            true,
            &mut || Ok("login-pw".to_string()),
            &mut |_| Ok(()),
            &mut verify,
        );
        assert_eq!(exit, 1);
        let state = read_cookie_source_state(&paths.cache_dir).unwrap();
        assert_eq!(state.status, CookieSourceStateKind::NeedsAuthorization);
    }

    #[test]
    fn setup_keychain_flow_success_records_ok_and_reports_cookie_count() {
        let home = tempfile::tempdir().unwrap();
        let paths = abx_core::paths::Paths::resolve(home.path(), |_| None);
        record_cookie_source_auth_required(&paths.cache_dir, "locked").unwrap();
        let mut seen_password = None;
        let mut verify = |verify_home: &Path| -> Result<Vec<ExportedCookie>> {
            assert_eq!(verify_home, paths.home.as_path());
            Ok(vec![sample_cookie()])
        };
        let exit = setup_keychain_flow(
            &paths,
            true,
            true,
            &mut || Ok("login-pw".to_string()),
            &mut |password| {
                seen_password = Some(password.to_string());
                Ok(())
            },
            &mut verify,
        );
        assert_eq!(exit, 0);
        assert_eq!(seen_password.as_deref(), Some("login-pw"));
        let state = read_cookie_source_state(&paths.cache_dir).unwrap();
        assert_eq!(state.status, CookieSourceStateKind::Ok);
        assert!(state.hint.is_none());
        assert!(state.last_error.is_none());
    }

    #[test]
    fn setup_linux_keychain_flow_verifies_export_and_records_locked_keyring() {
        let home = tempfile::tempdir().unwrap();
        let paths = abx_core::paths::Paths::resolve(home.path(), |_| None);
        record_cookie_source_auth_required(&paths.cache_dir, "locked").unwrap();
        let mut verify = |verify_home: &Path| -> Result<Vec<ExportedCookie>> {
            assert_eq!(verify_home, paths.home.as_path());
            Ok(vec![sample_cookie()])
        };
        assert_eq!(setup_linux_keychain_flow(&paths, &mut verify), 0);
        let state = read_cookie_source_state(&paths.cache_dir).unwrap();
        assert_eq!(state.status, CookieSourceStateKind::Ok);
        assert!(state.hint.is_none());

        let mut verify = |_: &Path| -> Result<Vec<ExportedCookie>> {
            Err(anyhow::Error::new(crate::chrome_cookie::ChromeCookieError::Keychain(
                KeychainError::Locked,
            )))
        };
        assert_eq!(setup_linux_keychain_flow(&paths, &mut verify), 1);
        let state = read_cookie_source_state(&paths.cache_dir).unwrap();
        assert_eq!(state.status, CookieSourceStateKind::NeedsAuthorization);
        assert_eq!(state.hint.as_deref(), Some(KEYCHAIN_AUTH_HINT));
        assert!(state.last_error.as_deref().unwrap_or_default().contains("已锁定"));
    }

    #[test]
    fn exported_cookie_row_accepts_legacy_and_canonical_same_site_values() {
        let mut cookie = sample_cookie();
        for (text, expected) in [
            ("none", 0),
            ("no_restriction", 0),
            ("No_Restriction", 0),
            ("Lax", 1),
            ("STRICT", 2),
            ("unspecified", -1),
        ] {
            cookie.same_site = Some(text.to_string());
            assert_eq!(exported_cookie_row(&cookie, 0).samesite, expected, "{text}");
        }
        cookie.same_site = None;
        assert_eq!(exported_cookie_row(&cookie, 0).samesite, -1);
    }

    fn source_node_with_peer(enabled: bool, send_cookie: bool) -> abx_core::config::NodeConfig {
        abx_core::config::NodeConfig {
            cookie_sync: CookieSyncMode::Source,
            peers: vec![abx_core::config::NodePeer {
                name: "win11".into(),
                hub: "u-win11".into(),
                node_id: "hub".into(),
                node_uid: "u-win11".into(),
                enabled,
                send_cookie,
                allow_chrome: false,
            }],
            ..abx_core::config::NodeConfig::default()
        }
    }

    fn source_state(status: CookieSourceStateKind) -> CookieSourceState {
        CookieSourceState {
            status,
            updated_at: 1,
            last_success_at: None,
            last_error: None,
            hint: None,
        }
    }

    #[test]
    fn cookie_source_setup_needed_only_for_first_enabled_send_target() {
        let enabled = source_node_with_peer(true, true);
        assert!(cookie_source_needs_setup(&enabled, None));
        assert!(cookie_source_needs_setup(
            &enabled,
            Some(&source_state(CookieSourceStateKind::NeedsAuthorization))
        ));
        assert!(!cookie_source_needs_setup(
            &enabled,
            Some(&source_state(CookieSourceStateKind::Ok))
        ));
        assert!(!cookie_source_needs_setup(
            &enabled,
            Some(&source_state(CookieSourceStateKind::Error))
        ));

        let send_off = source_node_with_peer(true, false);
        assert!(!cookie_source_needs_setup(&send_off, None));
        let disabled = source_node_with_peer(false, true);
        assert!(!cookie_source_needs_setup(&disabled, None));

        let sink = abx_core::config::NodeConfig {
            cookie_sync: CookieSyncMode::Sink,
            ..source_node_with_peer(true, true)
        };
        assert!(!cookie_source_needs_setup(&sink, None));
    }

    #[test]
    fn resolve_paths_uses_per_source_state_and_default_state() {
        let home = tempfile::tempdir().unwrap();
        let loaded = crate::config::load_from(home.path(), &|_| None).unwrap();
        // 无默认 source 时回退旧 sidecar
        assert_eq!(
            resolve_sidecar_path(&loaded, None).unwrap(),
            home.path().join(".agentcookie/cookies-plain.db")
        );
        assert!(set_default_source_if_absent(home.path(), "mac-1").unwrap());
        assert_eq!(
            resolve_sidecar_path(&loaded, None).unwrap(),
            source_sidecar_path(home.path(), "mac-1")
        );
        assert_eq!(
            resolve_sidecar_path(&loaded, Some("mac-2")).unwrap(),
            source_sidecar_path(home.path(), "mac-2")
        );
        assert_eq!(resolve_state_path(&loaded, None).unwrap(), loaded.state_path());
        assert_eq!(
            resolve_state_path(&loaded, Some("mac-1")).unwrap(),
            home.path().join(".cache/abx/states/mac-1.json"),
            "显式 source 必须使用稳定 uid 路径，不能受默认指针影响"
        );
        assert_eq!(
            resolve_state_path(&loaded, Some("mac-2")).unwrap(),
            home.path().join(".cache/abx/states/mac-2.json")
        );
        assert_eq!(
            normalized_source_key(&loaded, Some("mac-1")).unwrap(),
            Some("mac-1".to_string())
        );
        assert_eq!(
            normalized_source_key(&loaded, Some("mac-2")).unwrap(),
            Some("mac-2".to_string())
        );
        assert_eq!(normalized_source_key(&loaded, None).unwrap(), None);
    }

    #[tokio::test]
    async fn hub_role_source_tick_routes_via_self_uplink() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        let db = chrome_cookies_path(home.path());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, []).unwrap();
        let text = format!(
            "[node]\nrole = 'hub'\nid = 'hub-src'\nlisten = '0.0.0.0:7940'\nnetwork_token = 'hub-token'\nnode_key = '{}'\ncookie_sync = 'source'\n\
             [[node.peers]]\nname = 'leaf'\nhub = 'ignored-by-hub'\nnode_id = 'leaf'\nenabled = true\nsend_cookie = true\n",
            "c".repeat(64)
        );
        std::fs::write(&config, text).unwrap();
        let mut cache = SourceCache::default();
        let mut seen = None;
        source_worker_tick(
            home.path(),
            &config,
            &mut cache,
            async |_| Ok(vec![sample_cookie()]),
            async |addr, token, target, source, legacy, cookies| {
                seen = Some((
                    addr,
                    token.to_string(),
                    target.to_string(),
                    source.to_string(),
                    legacy.map(str::to_string),
                    cookies.len(),
                ));
                Ok(false)
            },
        )
        .await
        .unwrap();
        assert_eq!(
            seen,
            Some((
                "127.0.0.1:7940".parse().unwrap(),
                "hub-token".to_string(),
                "leaf".to_string(),
                abx_core::config::node_uid_from_key(&"c".repeat(64)),
                Some("hub-src".to_string()),
                1
            ))
        );
    }

    #[test]
    fn sanitize_reader_stderr_strips_control_chars_and_truncates() {
        let raw = format!("line1\r\nline2\t {}", "x".repeat(300));
        let cleaned = sanitize_reader_stderr(&raw);
        assert!(!cleaned.contains('\n') && !cleaned.contains('\r') && !cleaned.contains('\t'));
        assert!(cleaned.starts_with("line1 line2 "));
        assert_eq!(cleaned.chars().count(), 201);
        assert!(cleaned.ends_with('…'));
    }

    #[test]
    fn concurrent_sidecar_writes_are_serialized_by_lock() {
        let home = tempfile::tempdir().unwrap();
        let path = source_sidecar_path(home.path(), "mac-1");
        let lock_path = PathBuf::from(format!("{}.lock", path.display()));
        // 持锁期间另起线程写入：必须被阻塞（证明写入路径确实取了锁），而不是
        // 并发覆盖；释放后再写入应成功。相比“多线程狂写 + 数最终行数”，这种
        // 断言不依赖时序预算，慢速构建（llvm-cov）下也不会误报。
        let guard = crate::lock::acquire_lock(&path, "sidecar").unwrap();
        let home_for_write = home.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let result = write_source_sidecar(&home_for_write, "mac-1", &[sample_cookie()], 100);
            let _ = tx.send(result.is_ok());
        });
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "持锁期间写入不应完成");
        drop(guard);
        assert!(
            rx.recv_timeout(Duration::from_secs(10)).expect("释放锁后写入应完成"),
            "释放锁后写入应成功"
        );
        handle.join().unwrap();
        assert!(lock_path.exists(), "锁文件保留，避免删除重建导致 inode 竞态");
        let rows = crate::sync::read_sidecar(&path).unwrap();
        assert_eq!(rows.len(), 1);
    }
}
