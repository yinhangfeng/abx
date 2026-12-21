//! `abx skill show|install|uninstall`：查看/安装/卸载 abx 内置的 `abx` skill。
//!
//! skill 正文是随 CLI 版本发布的真实 `SKILL.md`（`crates/abx/skills/abx/SKILL.md`）；
//! `abx skill show` 只读输出同一份内容，`install` 写入 `~/.agents/skills/abx/SKILL.md`。

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::config::LoadedConfig;
use crate::sync::unix_now;
use crate::system::System;

/// 内置 skill 的目录名。
pub const SKILL_NAME: &str = "abx";
/// 内置 skill 的托管标记；`doctor` / `status` 用它判断安装的是 abx 版本。
pub const SKILL_MARKER: &str = "<!-- managed by abx -->";
/// 随 CLI 编译进二进制的完整 skill 正文。
pub const EMBEDDED_SKILL: &str = include_str!("../skills/abx/SKILL.md");

/// 一次 skill 安装/卸载的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillOutcome {
    /// `SKILL.md` 路径。
    pub path: PathBuf,
    /// 是否实际改动（写入/删除/恢复）。
    pub changed: bool,
    /// 覆盖前备份的路径（若有）。
    pub backup: Option<PathBuf>,
    /// 恢复的备份路径（uninstall 时若恢复）。
    pub restored_from: Option<PathBuf>,
    /// 是否 dry-run。
    pub dry_run: bool,
}

/// 查看内置 skill 内容的结果（不写文件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillShowOutcome {
    /// skill 名（固定为 `"abx"`）。
    pub name: String,
    /// 安装路径（`~/.agents/skills/abx/SKILL.md`）。
    pub path: PathBuf,
    /// 内容来源（固定为 `"embedded"`，随 CLI 版本发布）。
    pub source: String,
    /// 完整 SKILL.md 内容。
    pub content: String,
}

/// skill 安装选项。
#[derive(Debug, Clone, Copy, Default)]
pub struct SkillInstallOptions {
    /// 覆盖已有 skill（先备份）。
    pub force: bool,
    /// 只展示动作，不写文件。
    pub dry_run: bool,
}

/// `~/.agents/skills/abx/SKILL.md` 路径。
#[must_use]
pub fn skill_file_path(loaded: &LoadedConfig) -> PathBuf {
    loaded.paths.home.join(".agents").join("skills").join(SKILL_NAME).join("SKILL.md")
}

/// 返回 `abx skill install` 将写入的完整 skill 内容（只读，不创建/修改文件）。
#[must_use]
pub fn show(loaded: &LoadedConfig) -> SkillShowOutcome {
    SkillShowOutcome {
        name: SKILL_NAME.to_string(),
        path: skill_file_path(loaded),
        source: "embedded".to_string(),
        content: EMBEDDED_SKILL.to_string(),
    }
}

/// 安装 skill：写入内置 skill → 备份旧文件（若有）→ 覆盖。
///
/// # Errors
///
/// 已存在且未 `--force`、读写文件失败时返回错误。
pub fn install(
    loaded: &LoadedConfig,
    opts: &SkillInstallOptions,
    sys: &dyn System,
) -> Result<SkillOutcome> {
    let path = skill_file_path(loaded);
    let existing = sys.read_to_string(&path)?;
    if existing.is_some() && !opts.force {
        return Err(anyhow!("skill 已存在：{}（使用 --force 覆盖并备份旧文件）", path.display()));
    }
    let backup = existing.as_ref().map(|_| unique_backup_path(sys, &path));
    if !opts.dry_run {
        if let (Some(backup_path), Some(old_text)) = (&backup, &existing) {
            sys.write_file(backup_path, old_text, 0o600)?;
        }
        sys.write_file(&path, EMBEDDED_SKILL, 0o644)?;
    }
    Ok(SkillOutcome {
        path,
        changed: existing.as_deref() != Some(EMBEDDED_SKILL),
        backup,
        restored_from: None,
        dry_run: opts.dry_run,
    })
}

/// 卸载 skill：有 `SKILL.md.bak.*` 备份时恢复最新一份，否则删除 `SKILL.md`。
///
/// # Errors
///
/// 读目录、读备份或写删文件失败时返回错误。
pub fn uninstall(loaded: &LoadedConfig, dry_run: bool, sys: &dyn System) -> Result<SkillOutcome> {
    let path = skill_file_path(loaded);
    if !sys.exists(&path) {
        return Ok(SkillOutcome {
            path,
            changed: false,
            backup: None,
            restored_from: None,
            dry_run,
        });
    }
    let dir = path.parent().map(Path::to_path_buf);
    let mut backups: Vec<String> = match &dir {
        Some(dir) => sys
            .list_dir(dir)?
            .into_iter()
            .filter(|entry| entry.starts_with("SKILL.md.bak."))
            .collect(),
        None => Vec::new(),
    };
    backups.sort();
    let latest = backups.last().cloned().zip(dir);
    if let Some((backup_name, dir)) = latest {
        let backup_path = dir.join(&backup_name);
        if let Some(text) = sys.read_to_string(&backup_path)? {
            if !dry_run {
                sys.write_file(&path, &text, 0o644)?;
                sys.remove_file(&backup_path)?;
            }
            return Ok(SkillOutcome {
                path,
                changed: true,
                backup: None,
                restored_from: Some(backup_path),
                dry_run,
            });
        }
    }
    if !dry_run {
        sys.remove_file(&path)?;
    }
    Ok(SkillOutcome { path, changed: true, backup: None, restored_from: None, dry_run })
}

fn unique_backup_path(sys: &dyn System, path: &Path) -> PathBuf {
    let ts = unix_now();
    let dir = path.parent().map_or_else(PathBuf::new, Path::to_path_buf);
    let mut candidate = dir.join(format!("SKILL.md.bak.{ts}"));
    let mut counter = 2u64;
    while sys.exists(&candidate) {
        candidate = dir.join(format!("SKILL.md.bak.{ts}.{counter}"));
        counter += 1;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_skill_is_the_abx_skill() {
        assert!(EMBEDDED_SKILL.starts_with("---\nname: abx\n"));
        assert!(!EMBEDDED_SKILL.contains("---\n---"), "frontmatter 不应有重复结束线");
        assert!(EMBEDDED_SKILL.contains("description: Set up and operate abx node networks"));
        assert!(
            EMBEDDED_SKILL
                .contains("allowed-tools: Bash(abx:*), Bash(abw:*), Bash(npm:*), Bash(ssh:*)")
        );
        assert!(EMBEDDED_SKILL.contains(SKILL_MARKER));
        for kw in [
            "## 接通机器（安装 → hub → node → 审批）",
            "## 使用已接通的链路",
            "## 诊断",
            "## 边界",
            "完成标准：",
            "npm install -g abx-cli",
            "abx init --as hub",
            "abx init --as node --hub",
            "abx hub approve",
            "abw --node",
            "chrome://inspect/#remote-debugging",
            "abx doctor",
            "localStorage",
            "DBSC",
        ] {
            assert!(EMBEDDED_SKILL.contains(kw), "内置 skill 缺少 {kw}");
        }
        assert!(!EMBEDDED_SKILL.contains("name: agent-browser"));
        assert!(!EMBEDDED_SKILL.contains("## abx 扩展"), "不应是附加说明式扩展章节");
    }

    struct FakeSys {
        files: std::cell::RefCell<std::collections::BTreeMap<PathBuf, String>>,
        dirs: std::cell::RefCell<std::collections::BTreeMap<PathBuf, Vec<String>>>,
    }

    impl FakeSys {
        fn new() -> Self {
            Self {
                files: std::cell::RefCell::new(std::collections::BTreeMap::new()),
                dirs: std::cell::RefCell::new(std::collections::BTreeMap::new()),
            }
        }
    }

    impl System for FakeSys {
        fn read_to_string(&self, path: &Path) -> Result<Option<String>> {
            Ok(self.files.borrow().get(path).cloned())
        }
        fn write_file(&self, path: &Path, content: &str, _mode: u32) -> Result<()> {
            self.files.borrow_mut().insert(path.to_path_buf(), content.to_string());
            if let Some(parent) = path.parent() {
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let mut dirs = self.dirs.borrow_mut();
                let entries = dirs.entry(parent.to_path_buf()).or_default();
                if !entries.contains(&name) {
                    entries.push(name);
                }
            }
            Ok(())
        }
        fn remove_file(&self, path: &Path) -> Result<()> {
            self.files.borrow_mut().remove(path);
            if let Some(parent) = path.parent() {
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                if let Some(entries) = self.dirs.borrow_mut().get_mut(parent) {
                    entries.retain(|entry| entry != &name);
                }
            }
            Ok(())
        }
        fn copy_file(&self, _src: &Path, _dst: &Path, _mode: u32) -> Result<()> {
            Ok(())
        }
        fn exists(&self, path: &Path) -> bool {
            self.files.borrow().contains_key(path)
        }
        fn list_dir(&self, dir: &Path) -> Result<Vec<String>> {
            Ok(self.dirs.borrow().get(dir).cloned().unwrap_or_default())
        }
        fn create_dir_all(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
        fn run(&self, _program: &str, _args: &[&str]) -> Result<crate::system::CommandOutput> {
            Ok(crate::system::CommandOutput {
                code: Some(0),
                success: true,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
        fn is_macos(&self) -> bool {
            false
        }
        fn current_exe(&self) -> Result<PathBuf> {
            Ok(PathBuf::from("/fake/bin/abx"))
        }
        fn uid(&self) -> Option<u32> {
            Some(501)
        }
    }

    fn loaded_in(home: &Path) -> LoadedConfig {
        let paths = abx_core::paths::Paths::resolve(home, |_| None);
        LoadedConfig {
            config: abx_core::config::Config::default(),
            paths,
            rules: abx_core::config::DomainRules::default(),
            max_cookies: 3000,
        }
    }

    #[test]
    fn show_returns_embedded_content_without_writing() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let out = show(&loaded);
        assert_eq!(out.name, "abx");
        assert_eq!(out.source, "embedded");
        assert_eq!(out.path, skill_file_path(&loaded));
        assert_eq!(out.path, home.path().join(".agents/skills/abx/SKILL.md"));
        assert!(out.content.starts_with("---\nname: abx\n"));
        assert!(out.content.contains("abx init --as hub"));
        assert!(out.content.contains("abx hub approve"));
        assert!(out.content.contains(SKILL_MARKER));
        assert!(!out.path.exists(), "show 不应写文件");
    }

    #[test]
    fn install_backup_and_uninstall_restore() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::new();
        let target = skill_file_path(&loaded);
        sys.write_file(&target, "OLD CONTENT", 0o644).unwrap();
        // 未带 force 拒绝覆盖
        assert!(install(&loaded, &SkillInstallOptions::default(), &sys).is_err());
        // dry-run 不写文件
        let dry =
            install(&loaded, &SkillInstallOptions { force: true, dry_run: true }, &sys).unwrap();
        assert!(dry.dry_run);
        assert_eq!(sys.read_to_string(&target).unwrap().as_deref(), Some("OLD CONTENT"));
        // 实际安装：备份旧文件
        let out =
            install(&loaded, &SkillInstallOptions { force: true, dry_run: false }, &sys).unwrap();
        assert!(out.changed);
        let backup = out.backup.unwrap();
        assert_eq!(sys.read_to_string(&backup).unwrap().as_deref(), Some("OLD CONTENT"));
        assert!(sys.read_to_string(&target).unwrap().unwrap().contains(SKILL_MARKER));
        // 卸载：恢复备份
        let removed = uninstall(&loaded, false, &sys).unwrap();
        assert!(removed.changed);
        assert_eq!(removed.restored_from.as_deref(), Some(backup.as_path()));
        assert_eq!(sys.read_to_string(&target).unwrap().as_deref(), Some("OLD CONTENT"));
    }

    #[test]
    fn uninstall_without_backup_removes_file() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::new();
        let target = skill_file_path(&loaded);
        sys.write_file(&target, "ABX SKILL", 0o644).unwrap();
        let out = uninstall(&loaded, false, &sys).unwrap();
        assert!(out.changed);
        assert!(!sys.exists(&target));
        let again = uninstall(&loaded, false, &sys).unwrap();
        assert!(!again.changed);
    }
}
