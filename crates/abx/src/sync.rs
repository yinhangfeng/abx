//! `abx sync` 的 IO 层：只读打开 sidecar、生成 storageState 并原子写入。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use abx_core::config::DomainRules;
use abx_core::state::{SidecarRow, StateBuildOptions, StateBuildStats, build_state};
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

use crate::config::LoadedConfig;

/// 一次 `abx sync` 的结果（`--json` 输出中的 `data`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncOutcome {
    /// 最终生效的 state 路径。
    pub state_path: std::path::PathBuf,
    /// 读取的 sidecar 路径。
    pub sidecar_db: std::path::PathBuf,
    /// 本次是否重建了 state。
    pub rebuilt: bool,
    /// 重建时的统计信息；未重建或 sidecar 不存在时为 `null`。
    pub stats: Option<StateBuildStats>,
    /// sidecar 文件是否存在（不参与 JSON 输出）。
    #[serde(skip)]
    pub sidecar_exists: bool,
}

/// `abx sync` 的输入参数。
#[derive(Debug, Clone)]
pub struct SyncOptions {
    /// state 输出路径。
    pub state_path: std::path::PathBuf,
    /// sidecar 数据库路径。
    pub sidecar_db: std::path::PathBuf,
    /// 域过滤规则。
    pub rules: DomainRules,
    /// 最多保留条数。
    pub max_cookies: usize,
    /// 无条件重建。
    pub force: bool,
    /// 当前 Unix 秒（用于判断过期，便于测试注入）。
    pub now_unix_secs: i64,
}

impl SyncOptions {
    /// 由已加载配置构造，`now` 取当前时间。
    #[must_use]
    pub fn from_loaded(loaded: &LoadedConfig, force: bool) -> Self {
        Self {
            state_path: loaded.state_path().to_path_buf(),
            sidecar_db: loaded.sidecar_db().to_path_buf(),
            rules: loaded.rules.clone(),
            max_cookies: loaded.max_cookies,
            force,
            now_unix_secs: unix_now(),
        }
    }
}

/// 当前 Unix 秒。
#[must_use]
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// 按选项执行一次同步。
///
/// - sidecar 不存在：不报错，返回 `rebuilt=false`、`stats=null`；
/// - state 已存在且 mtime 不早于 sidecar 且未 `--force`：跳过，返回 `rebuilt=false`；
/// - 否则读 sidecar → 生成 state → 原子写入（文件 `0600`、目录 `0700`）。
///
/// # Errors
///
/// sidecar 打开/查询失败、写入 state 失败时返回错误。
pub fn sync(options: &SyncOptions) -> Result<SyncOutcome> {
    let outcome_base =
        |rebuilt: bool, stats: Option<StateBuildStats>, sidecar_exists: bool| SyncOutcome {
            state_path: options.state_path.clone(),
            sidecar_db: options.sidecar_db.clone(),
            rebuilt,
            stats,
            sidecar_exists,
        };
    if !options.sidecar_db.exists() {
        return Ok(outcome_base(false, None, false));
    }
    let _guard = crate::lock::acquire_lock(&options.state_path, "state")?;
    let sidecar_mtime = fs::metadata(&options.sidecar_db)
        .and_then(|m| m.modified())
        .with_context(|| format!("读取 sidecar 时间戳失败: {}", options.sidecar_db.display()))?;
    if !options.force
        && let Some(state_mtime) = file_mtime(&options.state_path)
        && state_mtime >= sidecar_mtime
    {
        return Ok(outcome_base(false, None, true));
    }
    let rows = read_sidecar(&options.sidecar_db)?;
    let stats = build_and_write_state(options, &rows)?;
    Ok(outcome_base(true, Some(stats), true))
}

/// 直接从内存中的 sidecar 行生成并原子写入 state。
///
/// 供本机 Chrome 导出使用：不创建本地 SQLite sidecar，但复用与 `abx sync`
/// 完全相同的过滤、属性映射和 `0600` 原子写入逻辑。
///
/// # Errors
///
/// 获取锁、生成 state JSON 或写入失败时返回错误。
pub fn write_state_rows(options: &SyncOptions, rows: &[SidecarRow]) -> Result<StateBuildStats> {
    let _guard = crate::lock::acquire_lock(&options.state_path, "state")?;
    build_and_write_state(options, rows)
}

fn build_and_write_state(options: &SyncOptions, rows: &[SidecarRow]) -> Result<StateBuildStats> {
    let build_options =
        StateBuildOptions { max_cookies: options.max_cookies, rules: options.rules.clone() };
    let (browser_state, stats) = build_state(rows, options.now_unix_secs, &build_options);
    let json = browser_state.to_json().map_err(|e| anyhow::anyhow!("{e}"))?;
    write_atomic(&options.state_path, &json)?;
    Ok(stats)
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// 只读打开 sidecar 并读出全部 cookie 行。
///
/// `expires_utc` / `last_access_utc` 用 `CAST(... AS TEXT)` 读出，避免大整数溢出。
///
/// # Errors
///
/// 数据库无法打开、缺少 `cookies` 表或行读取失败时返回错误。
pub fn read_sidecar(path: &Path) -> Result<Vec<SidecarRow>> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("只读打开 sidecar 失败: {}", path.display()))?;
    let mut stmt = conn
        .prepare(
            "SELECT host_key, name, value, path, CAST(expires_utc AS TEXT), \
             CAST(last_access_utc AS TEXT), is_secure, is_httponly, has_expires, \
             is_persistent, samesite FROM cookies",
        )
        .context("准备 sidecar 查询失败（cookies 表是否存在？）")?;
    let rows = stmt
        .query_map([], |row| {
            let host_key: Option<String> = row.get(0)?;
            let name: Option<String> = row.get(1)?;
            let value: Option<String> = row.get(2)?;
            let cookie_path: Option<String> = row.get(3)?;
            let expires_utc: Option<String> = row.get(4)?;
            let last_access_utc: Option<String> = row.get(5)?;
            let is_secure: Option<i64> = row.get(6)?;
            let is_httponly: Option<i64> = row.get(7)?;
            let has_expires: Option<i64> = row.get(8)?;
            let is_persistent: Option<i64> = row.get(9)?;
            let samesite: Option<i64> = row.get(10)?;
            Ok(SidecarRow {
                host_key: host_key.unwrap_or_default(),
                name: name.unwrap_or_default(),
                value: value.unwrap_or_default(),
                path: cookie_path.unwrap_or_default(),
                expires_utc,
                last_access_utc,
                is_secure: is_secure.unwrap_or(0) != 0,
                is_httponly: is_httponly.unwrap_or(0) != 0,
                has_expires: has_expires.unwrap_or(0) != 0,
                is_persistent: is_persistent.unwrap_or(0) != 0,
                samesite: samesite.unwrap_or(-1),
            })
        })
        .context("查询 sidecar 失败")?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.context("读取 sidecar 行失败")?);
    }
    Ok(out)
}

/// 原子写入 state：同目录临时文件（`0600`）写完并 `fsync` 后 rename 覆盖。
///
/// # Errors
///
/// 目录创建、临时文件写入或 rename 失败时返回错误（失败时清理临时文件）。
pub fn write_atomic(path: &Path, content: &str) -> Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir).with_context(|| format!("创建目录失败: {}", dir.display()))?;
    restrict_dir(dir);
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("state.json");
    let tmp_name = format!(".{file_name}.tmp.{}", std::process::id());
    let tmp = dir.join(tmp_name);
    // 清理上一次异常退出可能遗留的临时文件（忽略错误）
    let _ = fs::remove_file(&tmp);
    let mut open_options = OpenOptions::new();
    open_options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_options.mode(0o600);
    }
    let mut file = open_options
        .open(&tmp)
        .with_context(|| format!("创建临时 state 文件失败: {}", tmp.display()))?;
    let write_result = (|| -> Result<()> {
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(err.context("写入临时 state 文件失败"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).with_context(|| format!("替换 state 文件失败: {}", path.display()))?;
    Ok(())
}

#[cfg(unix)]
fn restrict_dir(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_dir(_dir: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use abx_core::state::CHROME_EPOCH_OFFSET_SECS;
    use std::path::PathBuf;
    use tempfile::TempDir;

    pub(crate) fn create_fake_sidecar(
        path: &Path,
        rows: &[(String, String, String, String, String, i64)],
    ) {
        let conn = Connection::open(path).unwrap();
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
        .unwrap();
        for (host, name, value, expires, last_access, samesite) in rows {
            conn.execute(
                "INSERT INTO cookies (host_key, name, value, path, expires_utc, is_secure, \
                 is_httponly, last_access_utc, has_expires, is_persistent, samesite) \
                 VALUES (?, ?, ?, '/', ?, 1, 0, ?, 1, 1, ?)",
                rusqlite::params![host, name, value, expires, last_access, samesite],
            )
            .unwrap();
        }
    }

    fn micros(delta_secs_from_now: i64, now: i64) -> String {
        ((i128::from(now) + i128::from(delta_secs_from_now) + CHROME_EPOCH_OFFSET_SECS) * 1_000_000)
            .to_string()
    }

    fn setup(rows: usize) -> (TempDir, PathBuf, PathBuf, i64) {
        let dir = tempfile::tempdir().unwrap();
        let sidecar = dir.path().join("cookies-plain.db");
        let state = dir.path().join("cache/abx/state.json");
        let now = 1_700_000_000;
        let data: Vec<(String, String, String, String, String, i64)> = (0..rows)
            .map(|i| {
                (
                    ".example.com".to_string(),
                    format!("c{i}"),
                    format!("v{i}"),
                    micros(3600, now),
                    micros(i64::try_from(i).unwrap(), now),
                    1,
                )
            })
            .collect();
        create_fake_sidecar(&sidecar, &data);
        (dir, sidecar, state, now)
    }

    fn options(sidecar: &Path, state: &Path, now: i64, force: bool) -> SyncOptions {
        SyncOptions {
            state_path: state.to_path_buf(),
            sidecar_db: sidecar.to_path_buf(),
            rules: DomainRules::default(),
            max_cookies: 3000,
            force,
            now_unix_secs: now,
        }
    }

    #[test]
    fn missing_sidecar_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let opts = options(&dir.path().join("nope.db"), &dir.path().join("state.json"), 0, false);
        let out = sync(&opts).unwrap();
        assert!(!out.rebuilt);
        assert!(out.stats.is_none());
        assert!(!out.sidecar_exists);
    }

    #[test]
    fn sync_rebuilds_then_skips_when_fresh() {
        let (_dir, sidecar, state_file, now) = setup(3);
        let first = sync(&options(&sidecar, &state_file, now, false)).unwrap();
        assert!(first.rebuilt);
        let summary = first.stats.unwrap();
        assert_eq!(summary.total, 3);
        assert_eq!(summary.kept, 3);
        assert!(state_file.exists());

        let second = sync(&options(&sidecar, &state_file, now, false)).unwrap();
        assert!(!second.rebuilt);
        assert!(second.stats.is_none());

        let forced = sync(&options(&sidecar, &state_file, now, true)).unwrap();
        assert!(forced.rebuilt);
        assert_eq!(forced.stats.unwrap().kept, 3);
    }

    #[test]
    fn newer_sidecar_mtime_triggers_rebuild() {
        let (_dir, sidecar, state_file, now) = setup(2);
        assert!(sync(&options(&sidecar, &state_file, now, false)).unwrap().rebuilt);
        let touched = SystemTime::now() + std::time::Duration::from_secs(5);
        OpenOptions::new().write(true).open(&sidecar).unwrap().set_modified(touched).unwrap();
        let out = sync(&options(&sidecar, &state_file, now, false)).unwrap();
        assert!(out.rebuilt);
    }

    #[test]
    fn writes_world_private_permissions() {
        let (_dir, sidecar, state_file, now) = setup(1);
        sync(&options(&sidecar, &state_file, now, false)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = fs::metadata(&state_file).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600, "state 文件应为 0600");
            let dir_mode =
                fs::metadata(state_file.parent().unwrap()).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "state 目录应为 0700");
        }
        let json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&state_file).unwrap()).unwrap();
        assert_eq!(json["cookies"].as_array().unwrap().len(), 1);
        assert_eq!(json["origins"], serde_json::json!([]));
        let cookie = &json["cookies"][0];
        for key in
            ["name", "value", "domain", "path", "expires", "size", "httpOnly", "secure", "session"]
        {
            assert!(cookie.get(key).is_some(), "缺少字段 {key}: {cookie}");
        }
        assert_eq!(cookie["sameSite"], "Lax");
    }

    #[test]
    fn outcome_serializes_camel_case_fields() {
        let (_dir, sidecar, state_file, now) = setup(1);
        let out = sync(&options(&sidecar, &state_file, now, false)).unwrap();
        let json = serde_json::to_value(&out).unwrap();
        assert!(json.get("statePath").is_some());
        assert!(json.get("sidecarDb").is_some());
        assert_eq!(json["rebuilt"], true);
        assert_eq!(json["stats"]["kept"], 1);
        assert!(json.get("sidecar_exists").is_none());
    }

    #[test]
    fn respects_domain_rules_and_cap() {
        let (_dir, sidecar, state_file, now) = setup(0);
        let blocked = vec![
            (
                ".example.com".to_string(),
                "a".to_string(),
                "1".to_string(),
                micros(3600, now),
                micros(1, now),
                1,
            ),
            (
                "ads.example.com".to_string(),
                "b".to_string(),
                "2".to_string(),
                micros(3600, now),
                micros(2, now),
                1,
            ),
        ];
        fs::remove_file(&sidecar).unwrap();
        create_fake_sidecar(&sidecar, &blocked);
        let mut opts = options(&sidecar, &state_file, now, false);
        opts.rules =
            DomainRules::new(&[".example.com".into()], &["ads.example.com".into()]).unwrap();
        opts.max_cookies = 1;
        let out = sync(&opts).unwrap();
        let summary = out.stats.unwrap();
        assert_eq!(summary.total, 2);
        assert_eq!(summary.kept, 1);
    }
}
