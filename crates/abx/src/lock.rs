//! 基于 `.lock` 文件的本机进程间互斥锁。
//!
//! 用于保护配置文件、session 注册表和 state 等“读改写”路径，避免多个 `abx`
//! 进程并发写导致更新丢失。锁文件创建采用 `create_new`，正常释放时删除；
//! 持有超过 30 秒视为陈旧锁自动清理，等待超时为 3 秒。

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};

const LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(3);
const STALE_LOCK_AFTER: Duration = Duration::from_secs(30);

/// `.lock` 文件的 RAII 守卫；释放时删除锁文件。
#[derive(Debug)]
pub struct FileLockGuard {
    path: PathBuf,
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 获取 `path` 对应的进程间互斥锁；`scope` 用于错误提示。
///
/// # Errors
///
/// 创建锁目录/锁文件失败或等待超时时返回错误。
pub fn acquire_lock(path: &Path, scope: &str) -> Result<FileLockGuard> {
    acquire_lock_with(path, scope, LOCK_WAIT_TIMEOUT, STALE_LOCK_AFTER)
}

/// 使用自定义等待上限与陈旧判定获取进程间互斥锁。
///
/// # Errors
///
/// 创建锁目录/锁文件失败或等待超时时返回错误。
pub fn acquire_lock_with(
    path: &Path,
    scope: &str,
    wait_timeout: Duration,
    stale_after: Duration,
) -> Result<FileLockGuard> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        create_private_dir_all(parent)
            .with_context(|| format!("创建{scope}目录失败: {}", parent.display()))?;
    }
    let lock_path = PathBuf::from(format!("{}.lock", path.display()));
    let deadline = Instant::now() + wait_timeout;
    loop {
        match open_new_lock_file(&lock_path) {
            Ok(_) => return Ok(FileLockGuard { path: lock_path }),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                if let Ok(meta) = std::fs::metadata(&lock_path)
                    && let Ok(modified) = meta.modified()
                    && modified.elapsed().is_ok_and(|elapsed| elapsed > stale_after)
                {
                    let _ = std::fs::remove_file(&lock_path);
                    continue;
                }
                if Instant::now() >= deadline {
                    return Err(anyhow!("等待{scope}锁超时: {}", path.display()));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("创建{scope}锁失败: {}", lock_path.display()));
            }
        }
    }
}

fn open_new_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_is_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested/config.toml");
        let lock_path = PathBuf::from(format!("{}.lock", target.display()));
        {
            let _guard = acquire_lock(&target, "测试").unwrap();
            assert!(lock_path.exists());
        }
        assert!(!lock_path.exists());
        let _guard = acquire_lock(&target, "测试").unwrap();
        assert!(lock_path.exists());
    }
}
