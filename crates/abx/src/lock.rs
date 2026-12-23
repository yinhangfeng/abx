//! 基于 OS 文件锁的本机进程间互斥锁。
//!
//! 用于保护配置文件、session 注册表、state 与常驻转发器元数据等“读改写”路径，
//! 避免多个 `abx` 进程并发写导致更新丢失。锁由操作系统文件锁（`File::try_lock`）
//! 持有，进程崩溃或退出时自动释放；锁文件本身保留，避免“删除后重建”引起 inode
//! 切换导致两个进程各自持有新锁的竞态。

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};

const LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(3);

/// `.lock` 文件的 RAII 守卫；释放时解锁并关闭文件描述符。
#[derive(Debug)]
pub struct FileLockGuard {
    file: File,
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// 获取 `path` 对应的进程间互斥锁；`scope` 用于错误提示。
///
/// # Errors
///
/// 创建锁目录/锁文件失败或等待超时时返回错误。
pub fn acquire_lock(path: &Path, scope: &str) -> Result<FileLockGuard> {
    acquire_lock_with(path, scope, LOCK_WAIT_TIMEOUT)
}

/// 使用自定义等待上限获取进程间互斥锁。
///
/// # Errors
///
/// 创建锁目录/锁文件失败或等待超时时返回错误。
pub fn acquire_lock_with(
    path: &Path,
    scope: &str,
    wait_timeout: Duration,
) -> Result<FileLockGuard> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        create_private_dir_all(parent)
            .with_context(|| format!("创建{scope}目录失败: {}", parent.display()))?;
    }
    let lock_path = Path::new(&format!("{}.lock", path.display())).to_path_buf();
    let file = open_lock_file(&lock_path)
        .with_context(|| format!("打开{scope}锁失败: {}", lock_path.display()))?;
    let deadline = Instant::now() + wait_timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(FileLockGuard { file }),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(anyhow!("等待{scope}锁超时: {}", path.display()));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(TryLockError::Error(err)) => {
                return Err(err)
                    .with_context(|| format!("获取{scope}锁失败: {}", lock_path.display()));
            }
        }
    }
}

fn open_lock_file(path: &Path) -> std::io::Result<File> {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && !meta.file_type().is_file()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("锁路径不是普通文件: {}", path.display()),
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)?;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("锁目录不是普通目录: {}", path.display()),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_is_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested/config.toml");
        let lock_path = Path::new(&format!("{}.lock", target.display())).to_path_buf();
        {
            let _guard = acquire_lock(&target, "测试").unwrap();
            assert!(lock_path.exists());
        }
        assert!(lock_path.exists(), "锁文件保留，避免删除重建导致 inode 竞态");
        let _guard = acquire_lock(&target, "测试").unwrap();
    }

    #[test]
    fn second_lock_waits_until_first_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("data.json");
        let first = acquire_lock(&target, "测试").unwrap();
        let started = Instant::now();
        let result = acquire_lock_with(&target, "测试", Duration::from_millis(120));
        assert!(result.is_err(), "持锁期间第二个获取应超时");
        assert!(started.elapsed() >= Duration::from_millis(100));
        drop(first);
        let _second = acquire_lock(&target, "测试").unwrap();
    }
}
