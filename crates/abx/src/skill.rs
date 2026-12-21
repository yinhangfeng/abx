//! `abx skill show|install|uninstall`：查看/安装/卸载 abx 内置的 `abw` + `abx` skill（默认覆盖 agent-browser）。
//!
//! skill 正文是版本随 CLI 发布的真实 `SKILL.md`（`crates/abx/skills/agent-browser/SKILL.md`），
//! 不再改写第三方 agent-browser stub；`abx skill show` 只读输出同一份内容。

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::config::LoadedConfig;
use crate::sync::unix_now;
use crate::system::System;

/// 默认安装的 skill 目录名（覆盖官方 agent-browser skill，让浏览器任务走 `abw`）。
pub const DEFAULT_SKILL_NAME: &str = "agent-browser";
/// 内置 skill 的托管标记；`doctor` / `status` 用它判断安装的是 abx 版本。
pub const SKILL_MARKER: &str = "<!-- managed by abx -->";
/// 随 CLI 编译进二进制的完整 skill 正文。
pub const EMBEDDED_SKILL: &str = include_str!("../skills/agent-browser/SKILL.md");

/// 一次 skill 安装/卸载的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillOutcome {
    /// skill 名（目录名）。
    pub name: String,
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
    /// uninstall 时因文件不属于 abx 管理而保留，未删除。
    pub preserved_unmanaged: bool,
}

/// 查看内置 skill 内容的结果（不写文件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillShowOutcome {
    /// skill 名（目录名）。
    pub name: String,
    /// 安装路径（`~/.agents/skills/<name>/SKILL.md`）。
    pub path: PathBuf,
    /// 内容来源（固定为 `"embedded"`，随 CLI 版本发布）。
    pub source: String,
    /// 完整 SKILL.md 内容。
    pub content: String,
}

/// skill 安装选项。
#[derive(Debug, Clone, Default)]
pub struct SkillInstallOptions {
    /// 目录名（默认 `agent-browser`）。
    pub name: Option<String>,
    /// 覆盖已有同名 skill（先备份）。
    pub force: bool,
    /// 只展示动作，不写文件。
    pub dry_run: bool,
}

/// 按目标 skill 名渲染内置 skill：只改写 frontmatter 的 `name`。
#[must_use]
pub fn render_skill(skill_name: &str) -> String {
    let mut rendered = rewrite_frontmatter_name(EMBEDDED_SKILL, skill_name);
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    rendered
}

fn rewrite_frontmatter_name(text: &str, skill_name: &str) -> String {
    let Some(rest) = text.strip_prefix("---\n") else {
        return format!("---\nname: {skill_name}\n---\n\n{text}");
    };
    let Some(end) = rest.find("\n---") else {
        return format!("---\nname: {skill_name}\n---\n\n{text}");
    };
    let (front, after) = rest.split_at(end);
    let body = after.strip_prefix("\n---").unwrap_or(after);
    let mut lines: Vec<String> = front.lines().map(str::to_string).collect();
    let mut replaced = false;
    for line in &mut lines {
        if line.trim_start().starts_with("name:") {
            *line = format!("name: {skill_name}");
            replaced = true;
            break;
        }
    }
    if !replaced {
        lines.insert(0, format!("name: {skill_name}"));
    }
    format!("---\n{}\n---{}", lines.join("\n"), body)
}

/// 校验 skill 目录名（仅允许字母数字、`-`、`_`）。
///
/// # Errors
///
/// 名称为空、含路径分隔符或非法字符时返回错误。
pub fn validate_skill_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name != "."
        && name != ".."
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if valid {
        Ok(())
    } else {
        Err(anyhow!("无效的 skill 名 `{name}`（只允许字母、数字、- 与 _）"))
    }
}

/// `~/.agents/skills/<name>/SKILL.md` 路径。
#[must_use]
pub fn skill_file_path(loaded: &LoadedConfig, name: &str) -> PathBuf {
    loaded.paths.home.join(".agents").join("skills").join(name).join("SKILL.md")
}

/// 返回 `abx skill install` 将写入的完整 skill 内容（只读，不创建/修改文件）。
///
/// # Errors
///
/// skill 名非法时返回错误。
pub fn show(loaded: &LoadedConfig, name: Option<&str>) -> Result<SkillShowOutcome> {
    let name = name.unwrap_or(DEFAULT_SKILL_NAME).to_string();
    validate_skill_name(&name)?;
    Ok(SkillShowOutcome {
        path: skill_file_path(loaded, &name),
        content: render_skill(&name),
        name,
        source: "embedded".to_string(),
    })
}

fn validate_skill_content(content: &str) -> Result<()> {
    let Some(rest) = content.strip_prefix("---\n") else {
        return Err(anyhow!("skill 缺少 YAML frontmatter（应以 --- 开头）"));
    };
    let Some(end) = rest.find("\n---") else {
        return Err(anyhow!("skill 的 YAML frontmatter 缺少结束分隔线 ---"));
    };
    let front = &rest[..end];
    let has_name = front.lines().any(|line| {
        line.trim_start().strip_prefix("name:").is_some_and(|value| !value.trim().is_empty())
    });
    if !has_name {
        return Err(anyhow!("skill frontmatter 缺少非空 name 字段"));
    }
    Ok(())
}

/// 在 `~/.agents/skills/` 下找到的由 abx 托管的 skill。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledSkill {
    /// 目录名。
    pub name: String,
    /// `SKILL.md` 路径。
    pub path: PathBuf,
}

/// 查找本机已安装的 abx 托管 skill（优先默认名，兼容 `abx skill install --name` 的自定义名）。
#[must_use]
pub fn find_installed_skill(loaded: &LoadedConfig, sys: &dyn System) -> Option<InstalledSkill> {
    let root = loaded.paths.home.join(".agents").join("skills");
    let mut names = sys.list_dir(&root).ok()?;
    names.sort();
    names.sort_by_key(|name| (name != DEFAULT_SKILL_NAME, name.clone()));
    for name in names {
        if validate_skill_name(&name).is_err() {
            continue;
        }
        let path = skill_file_path(loaded, &name);
        if sys.read_to_string(&path).ok().flatten().is_some_and(|text| text.contains(SKILL_MARKER))
        {
            return Some(InstalledSkill { name, path });
        }
    }
    None
}

/// 安装 skill：写入内置 skill → 备份旧文件（若有）→ 覆盖。
///
/// # Errors
///
/// skill 名非法、已存在且未 `--force`、读写文件失败时返回错误。
pub fn install(
    loaded: &LoadedConfig,
    opts: &SkillInstallOptions,
    sys: &dyn System,
) -> Result<SkillOutcome> {
    let name = opts.name.clone().unwrap_or_else(|| DEFAULT_SKILL_NAME.to_string());
    validate_skill_name(&name)?;
    let content = render_skill(&name);
    validate_skill_content(&content)?;
    let path = skill_file_path(loaded, &name);
    let existing = sys.read_to_string(&path)?;
    if existing.is_some() && !opts.force {
        return Err(anyhow!("skill 已存在：{}（使用 --force 覆盖并备份旧文件）", path.display()));
    }
    let changed = existing.as_deref() != Some(content.as_str());
    if !changed {
        return Ok(SkillOutcome {
            name,
            path,
            changed: false,
            backup: None,
            restored_from: None,
            dry_run: opts.dry_run,
            preserved_unmanaged: false,
        });
    }
    let backup = existing.as_ref().map(|_| unique_backup_path(sys, &path));
    if !opts.dry_run {
        if let (Some(backup_path), Some(old_text)) = (&backup, &existing) {
            sys.write_file(backup_path, old_text, 0o600)?;
        }
        sys.write_file(&path, &content, 0o644)?;
    }
    Ok(SkillOutcome {
        name,
        path,
        changed,
        backup,
        restored_from: None,
        dry_run: opts.dry_run,
        preserved_unmanaged: false,
    })
}

/// 卸载 skill：有 `SKILL.md.bak.*` 备份时恢复最新一份，否则删除 `SKILL.md`。
///
/// # Errors
///
/// 读目录、读备份或写删文件失败时返回错误。
pub fn uninstall(
    loaded: &LoadedConfig,
    name: Option<&str>,
    dry_run: bool,
    sys: &dyn System,
) -> Result<SkillOutcome> {
    let name = name.unwrap_or(DEFAULT_SKILL_NAME).to_string();
    validate_skill_name(&name)?;
    let path = skill_file_path(loaded, &name);
    if !sys.exists(&path) {
        return Ok(SkillOutcome {
            name,
            path,
            changed: false,
            backup: None,
            restored_from: None,
            dry_run,
            preserved_unmanaged: false,
        });
    }
    let current = sys.read_to_string(&path)?;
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
                name,
                path,
                changed: true,
                backup: None,
                restored_from: Some(backup_path),
                dry_run,
                preserved_unmanaged: false,
            });
        }
    }
    // 无备份且文件不带 abx 托管标记：这是用户自己的 skill，不能删除。
    if !current.as_deref().is_some_and(|text| text.contains(SKILL_MARKER)) {
        return Ok(SkillOutcome {
            name,
            path,
            changed: false,
            backup: None,
            restored_from: None,
            dry_run,
            preserved_unmanaged: current.is_some(),
        });
    }
    if !dry_run {
        sys.remove_file(&path)?;
    }
    Ok(SkillOutcome {
        name,
        path,
        changed: true,
        backup: None,
        restored_from: None,
        dry_run,
        preserved_unmanaged: false,
    })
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
    fn embedded_skill_is_a_complete_agent_skill() {
        assert!(EMBEDDED_SKILL.starts_with("---\nname: agent-browser\n"));
        assert!(!EMBEDDED_SKILL.contains("---\n---"), "frontmatter 不应有重复结束线");
        assert!(EMBEDDED_SKILL.contains(
            "description: Operate abx node networks (hub/node), Chrome cookie sync, browser automation, and remote Chrome through abw."
        ));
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
            "abw skills get core",
            "SESSION=\"$(abw session id --scope worktree)\"",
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
        assert!(!EMBEDDED_SKILL.contains("## abx 扩展"), "不应再是附加说明式扩展章节");
    }

    #[test]
    fn custom_skill_name_rewrites_frontmatter_only() {
        let out = render_skill("my-abw");
        assert!(out.starts_with("---\nname: my-abw\n"), "{out}");
        assert!(!out.starts_with("---\nname: agent-browser\n"));
        assert!(out.contains(
            "description: Operate abx node networks (hub/node), Chrome cookie sync, browser automation, and remote Chrome through abw."
        ));
        assert!(out.contains("allowed-tools: Bash(abx:*), Bash(abw:*), Bash(npm:*), Bash(ssh:*)"));
        assert!(out.contains(SKILL_MARKER));
        assert!(out.contains("abw --session \"$SESSION\" open https://example.com"));
    }

    #[test]
    fn skill_name_validation() {
        for ok in ["agent-browser", "my_skill", "abc123"] {
            assert!(validate_skill_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", "../x", "a/b", "a b", "."] {
            assert!(validate_skill_name(bad).is_err(), "{bad}");
        }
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
        let out = show(&loaded, None).unwrap();
        assert_eq!(out.name, "agent-browser");
        assert_eq!(out.source, "embedded");
        assert_eq!(out.path, skill_file_path(&loaded, "agent-browser"));
        assert!(out.content.starts_with("---\nname: agent-browser\n"));
        assert!(out.content.contains("abw skills get core"));
        assert!(out.content.contains("abx init --as hub"));
        assert!(out.content.contains("abx hub approve"));
        assert!(out.content.contains(SKILL_MARKER));
        assert!(!out.path.exists(), "show 不应写文件");

        let custom = show(&loaded, Some("my-abw")).unwrap();
        assert_eq!(custom.name, "my-abw");
        assert_eq!(custom.source, "embedded");
        assert!(custom.content.starts_with("---\nname: my-abw\n"));
        assert!(show(&loaded, Some("../bad")).is_err());
    }

    #[test]
    fn install_backup_and_uninstall_restore() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::new();
        let target = skill_file_path(&loaded, "agent-browser");
        sys.write_file(&target, "OLD CONTENT", 0o644).unwrap();
        // 未带 force 拒绝覆盖
        assert!(install(&loaded, &SkillInstallOptions::default(), &sys).is_err());
        // dry-run 不写文件
        let dry = install(
            &loaded,
            &SkillInstallOptions { force: true, dry_run: true, ..SkillInstallOptions::default() },
            &sys,
        )
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(sys.read_to_string(&target).unwrap().as_deref(), Some("OLD CONTENT"));
        // 实际安装：备份旧文件
        let out = install(
            &loaded,
            &SkillInstallOptions { force: true, ..SkillInstallOptions::default() },
            &sys,
        )
        .unwrap();
        assert!(out.changed);
        let backup = out.backup.unwrap();
        assert_eq!(sys.read_to_string(&backup).unwrap().as_deref(), Some("OLD CONTENT"));
        assert!(sys.read_to_string(&target).unwrap().unwrap().contains(SKILL_MARKER));
        // 再次强制安装相同内容不应重复备份/重写
        let unchanged = install(
            &loaded,
            &SkillInstallOptions { force: true, ..SkillInstallOptions::default() },
            &sys,
        )
        .unwrap();
        assert!(!unchanged.changed);
        assert!(unchanged.backup.is_none());
        // 卸载：恢复备份
        let removed = uninstall(&loaded, None, false, &sys).unwrap();
        assert!(removed.changed);
        assert_eq!(removed.restored_from.as_deref(), Some(backup.as_path()));
        assert_eq!(sys.read_to_string(&target).unwrap().as_deref(), Some("OLD CONTENT"));
    }

    #[test]
    fn uninstall_without_backup_removes_managed_file() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::new();
        let target = skill_file_path(&loaded, "demo");
        sys.write_file(&target, &format!("ABW SKILL\n{SKILL_MARKER}\n"), 0o644).unwrap();
        let out = uninstall(&loaded, Some("demo"), false, &sys).unwrap();
        assert!(out.changed);
        assert!(!out.preserved_unmanaged);
        assert!(!sys.exists(&target));
        let again = uninstall(&loaded, Some("demo"), false, &sys).unwrap();
        assert!(!again.changed);
    }

    #[test]
    fn uninstall_without_backup_preserves_unmanaged_file() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::new();
        let target = skill_file_path(&loaded, "demo");
        sys.write_file(&target, "USER OWN SKILL", 0o644).unwrap();
        let out = uninstall(&loaded, Some("demo"), false, &sys).unwrap();
        assert!(!out.changed);
        assert!(out.preserved_unmanaged);
        assert_eq!(sys.read_to_string(&target).unwrap().as_deref(), Some("USER OWN SKILL"));
    }

    #[test]
    fn find_installed_skill_detects_custom_name() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = crate::system::RealSystem;
        let target = skill_file_path(&loaded, "my-abw");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, format!("SKILL\n{SKILL_MARKER}\n")).unwrap();
        let found = find_installed_skill(&loaded, &sys).unwrap();
        assert_eq!(found.name, "my-abw");
        assert_eq!(found.path, target);
    }

    #[test]
    fn validate_skill_content_requires_frontmatter_and_name() {
        assert!(validate_skill_content("---\nname: demo\ndescription: d\n---\nbody").is_ok());
        assert!(validate_skill_content("plain text").is_err());
        assert!(validate_skill_content("---\ndescription: d\n---\nbody").is_err());
    }
}
