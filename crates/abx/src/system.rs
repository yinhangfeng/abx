//! 系统副作用抽象（文件、目录与子进程），便于 `abx init` / `abx uninstall` 在测试中注入假实现。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow};

/// 子进程执行结果（spawn 失败走 `Err`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// 退出码（被信号终止时为 `None`）。
    pub code: Option<i32>,
    /// 是否成功（退出码 0）。
    pub success: bool,
    /// 标准输出。
    pub stdout: String,
    /// 标准错误。
    pub stderr: String,
}

/// 系统操作接口：真实实现见 [`RealSystem`]，测试可替换为内存假实现。
pub trait System {
    /// 读取文本文件；不存在返回 `Ok(None)`。
    ///
    /// # Errors
    ///
    /// 读取失败或内容不是 UTF-8 时返回错误。
    fn read_to_string(&self, path: &Path) -> Result<Option<String>>;

    /// 写入文本文件（自动创建父目录；Unix 下按 `mode` 设权限并尽量原子替换）。
    ///
    /// # Errors
    ///
    /// 创建目录或写入失败时返回错误。
    fn write_file(&self, path: &Path, content: &str, mode: u32) -> Result<()>;

    /// 删除文件；不存在不算错误。
    ///
    /// # Errors
    ///
    /// 删除失败时返回错误。
    fn remove_file(&self, path: &Path) -> Result<()>;

    /// 复制文件（自动创建目标父目录；Unix 下按 `mode` 设权限）。
    ///
    /// # Errors
    ///
    /// 读取源文件或写入目标失败时返回错误。
    fn copy_file(&self, src: &Path, dst: &Path, mode: u32) -> Result<()>;

    /// 返回符号链接记录的目标（即使已悬空）；普通文件或路径不存在时返回 `None`。
    ///
    /// # Errors
    ///
    /// 无法检查路径时返回错误。
    fn read_link(&self, _path: &Path) -> Result<Option<PathBuf>> {
        Ok(None)
    }

    /// 在空路径创建文件符号链接并按需创建父目录；已有任何条目时不替换，返回 `false`。
    ///
    /// # Errors
    ///
    /// 创建目录或链接失败时返回错误。
    fn symlink_if_absent(&self, _src: &Path, _dst: &Path) -> Result<bool> {
        Err(anyhow!("当前系统不支持创建符号链接"))
    }

    /// 路径是否存在（文件或目录）。
    fn exists(&self, path: &Path) -> bool;

    /// 列出目录条目名（不存在返回空列表）。
    ///
    /// # Errors
    ///
    /// 读取目录失败时返回错误。
    fn list_dir(&self, dir: &Path) -> Result<Vec<String>>;

    /// 递归创建目录（Unix 下设为 0700）。
    ///
    /// # Errors
    ///
    /// 创建失败时返回错误。
    fn create_dir_all(&self, path: &Path) -> Result<()>;

    /// 执行子进程并收集输出（stdin 为 null）。
    ///
    /// # Errors
    ///
    /// 进程无法启动时返回错误。
    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput>;

    /// 当前是否 macOS。
    fn is_macos(&self) -> bool;

    /// 当前可执行文件路径。
    ///
    /// # Errors
    ///
    /// 无法获取时返回错误。
    fn current_exe(&self) -> Result<PathBuf>;

    /// 当前进程 uid（Unix）。
    fn uid(&self) -> Option<u32>;

    /// 当前主机名（用于 `abx init` 未指定节点 id 时兜底）。
    fn hostname(&self) -> Option<String> {
        None
    }

    /// 文件修改时间（Unix 秒）；不存在或无法获取时返回 `None`。
    fn modified(&self, path: &Path) -> Option<i64> {
        let modified = std::fs::metadata(path).ok()?.modified().ok()?;
        let secs = modified.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        i64::try_from(secs).ok()
    }
}

/// 真实系统实现。
#[derive(Debug, Clone, Copy, Default)]
pub struct RealSystem;

impl System for RealSystem {
    fn read_to_string(&self, path: &Path) -> Result<Option<String>> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err).with_context(|| format!("读取文件失败: {}", path.display())),
        }
    }

    fn write_file(&self, path: &Path, content: &str, mode: u32) -> Result<()> {
        let parent = path.parent().ok_or_else(|| anyhow!("路径没有父目录: {}", path.display()))?;
        ensure_private_dir(parent)?;
        let tmp = tmp_sibling(path);
        write_private_file(&tmp, content, mode)?;
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err).with_context(|| format!("写入文件失败: {}", path.display()));
        }
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).with_context(|| format!("删除文件失败: {}", path.display())),
        }
    }

    fn copy_file(&self, src: &Path, dst: &Path, mode: u32) -> Result<()> {
        let bytes =
            std::fs::read(src).with_context(|| format!("读取源文件失败: {}", src.display()))?;
        if let Some(parent) = dst.parent() {
            ensure_private_dir(parent)?;
        }
        write_private_bytes(dst, &bytes, mode)
            .with_context(|| format!("写入目标文件失败: {}", dst.display()))
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn read_link(&self, path: &Path) -> Result<Option<PathBuf>> {
        use std::io::ErrorKind;
        match std::fs::read_link(path) {
            Ok(target) => Ok(Some(target)),
            Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) => {
                Ok(None)
            }
            Err(err) => Err(err).with_context(|| format!("检查链接失败: {}", path.display())),
        }
    }

    #[cfg(unix)]
    fn symlink_if_absent(&self, src: &Path, dst: &Path) -> Result<bool> {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建目录失败: {}", parent.display()))?;
        }
        match std::os::unix::fs::symlink(src, dst) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(err) => Err(err).with_context(|| format!("创建链接失败: {}", dst.display())),
        }
    }

    fn list_dir(&self, dir: &Path) -> Result<Vec<String>> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => {
                return Err(err).with_context(|| format!("读取目录失败: {}", dir.display()));
            }
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.with_context(|| format!("读取目录项失败: {}", dir.display()))?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.sort();
        Ok(names)
    }

    fn create_dir_all(&self, path: &Path) -> Result<()> {
        ensure_private_dir(path)
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<CommandOutput> {
        let output = Command::new(program)
            .args(args)
            .output()
            .with_context(|| format!("执行 `{program}` 失败"))?;
        Ok(CommandOutput {
            code: output.status.code(),
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn is_macos(&self) -> bool {
        cfg!(target_os = "macos")
    }

    fn current_exe(&self) -> Result<PathBuf> {
        std::env::current_exe().context("无法获取当前可执行文件路径")
    }

    fn uid(&self) -> Option<u32> {
        #[cfg(unix)]
        {
            let output = Command::new("id").arg("-u").output().ok()?;
            if !output.status.success() {
                return None;
            }
            String::from_utf8_lossy(&output.stdout).trim().parse::<u32>().ok()
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    fn hostname(&self) -> Option<String> {
        if let Ok(output) = Command::new("hostname").output()
            && output.status.success()
        {
            let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
        std::env::var("HOSTNAME")
            .ok()
            .or_else(|| std::env::var("COMPUTERNAME").ok())
            .filter(|name| !name.trim().is_empty())
    }
}

fn tmp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map_or_else(|| "abx-tmp".to_string(), |n| n.to_string_lossy().into_owned());
    path.with_file_name(format!(".{name}.abx-tmp.{}", std::process::id()))
}

fn write_private_file(path: &Path, content: &str, mode: u32) -> Result<()> {
    write_private_bytes(path, content.as_bytes(), mode)
}

fn write_private_bytes(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    let mut file =
        options.open(path).with_context(|| format!("打开文件失败: {}", path.display()))?;
    file.write_all(bytes).with_context(|| format!("写入文件失败: {}", path.display()))?;
    file.sync_all().ok();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .with_context(|| format!("设置文件权限失败: {}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
    }
    Ok(())
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("创建目录失败: {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}
