//! `abx skill show|install|uninstall`：查看/安装/卸载改版为 `abw` 并追加「abx 扩展」章节的官方 agent-browser skill。

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::agent_browser::AgentBrowser;
use crate::config::LoadedConfig;
use crate::sync::unix_now;
use crate::system::System;

/// 默认安装的 skill 目录名。
pub const DEFAULT_SKILL_NAME: &str = "agent-browser";
/// 追加章节的标题（uninstall 时用于识别是否由 abx 生成）。
pub const EXTENSION_HEADING: &str = "## abx 扩展";
/// 未找到官方 agent-browser skill 时使用的内置 stub。
pub const BUILTIN_STUB: &str = r#"---
name: agent-browser
description: Browser automation CLI for AI agents. Fast browser control via accessibility tree snapshots and ref-based element selection. Use when the user needs to inspect pages, click elements, fill forms, take screenshots, or automate web workflows.
allowed-tools: Bash(agent-browser:*)
---

# agent-browser

Browser automation CLI for AI agents. Use `agent-browser` for web automation tasks.

## Quick start

```bash
agent-browser open https://example.com
agent-browser snapshot -i
agent-browser click @e1
agent-browser fill @e2 "text"
agent-browser close
```

## Common commands

- `agent-browser open <url>` — navigate to a URL
- `agent-browser snapshot -i` — get an interactive accessibility snapshot
- `agent-browser click @ref` / `agent-browser fill @ref <text>` — interact with elements
- `agent-browser screenshot <path>` — save a screenshot
- `agent-browser close` — close the browser
- `agent-browser skills get core` — read the full command reference
"#;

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
}

/// 查看内置/将安装 skill 内容的结果（不写文件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillShowOutcome {
    /// skill 名（目录名）。
    pub name: String,
    /// 安装路径（`~/.agents/skills/<name>/SKILL.md`）。
    pub path: PathBuf,
    /// 内容来源：`"agent-browser"`（已安装包自带的 stub）或 `"builtin"`（内置副本）。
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

/// 把官方 stub 改版为 `abw` 版并追加「abx 扩展」章节。
///
/// 单次替换 `agent-browser` → `abw`（不会重复替换），frontmatter 的 `name` 改写为 `skill_name`。
#[must_use]
pub fn transform_skill(stub: &str, skill_name: &str) -> String {
    let replaced = stub.replace("agent-browser", "abw");
    let renamed = rewrite_frontmatter_name(&replaced, skill_name);
    format!("{}\n\n{}\n", renamed.trim_end(), extension_section())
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

/// 「abx 扩展」章节内容（中文）。
#[must_use]
pub fn extension_section() -> &'static str {
    r#"## abx 扩展（abw cookie 同步）

本节由 `abx` 追加。`abw` 是 agent-browser 的 wrapper：默认先刷新 storageState，并给新启动的浏览器注入
`--state <statePath>`，让远端 session 直接带上 Mac Chrome 的登录 cookie。

### 默认 cookie 同步与关闭

- 默认（`abw open ...`）：自动 `abx sync` 并在命令最前面注入 `--state`；session 记为 `managed`（`cookieSync=true`）。
- 关闭同步：`abw --no-cookie-sync open ...` 或设置 `ABX_NO_COOKIE_SYNC=1`；不刷新、不注入 `--state`，该 session 记为
  `disabled`（`abx watch` 不会碰它）。
- 自己管理 state：显式传 `--state <file>` 或设置 `AGENT_BROWSER_STATE` 时 abw 不覆盖、不刷新（也不会被 watcher 注入）。
- `--strict-cookie-sync`：state 同步失败时直接中止（默认只告警并继续启动）。

### session 规范

- 每个 worktree / 任务用独立 session id：

  ```bash
  SESSION="$(abw session id --scope worktree)"
  abw --session "$SESSION" open https://example.com
  ```

- 后续所有命令都带上 `--session "$SESSION"`，`abx watch` 才能把新 cookie 增量注入到这个活跃 session。

### 什么时候不要同步

- 测试账号、公开浏览、临时验证等不需要登录态的场景：使用 `--no-cookie-sync`。
- 连接外部浏览器的场景（`--cdp <port|url>`、`--auto-connect`、`--remote`）：abw 自动跳过 state 注入，session 记为
  `external`，永不注入。

### 运行中刷新 cookie

- `abx watch`：常驻监听 sidecar 变化，只给活跃的 `managed` session 增量注入。
- 手动注入一次：`abx inject --session <name>`、`abx inject --cdp <url>`、`abx inject --all-managed`；
  加 `--dry-run`（`abx watch --dry-run`）只列出将注入的 session 与跳过原因，不发 CDP。

### 首次接入与节点网络

- 固定地址机器（通常 Linux 服务器）初始化 hub：`abx init --as hub`。默认监听 `0.0.0.0:7940`，并默认启用
  cookie sink（`127.0.0.1:9998`）；跨机访问需放行 TCP 7940（协议为明文，仅用于可信局域网 / WireGuard）。
- 其他机器初始化为 node：`abx init --as node --hub <hub-host:7940>`。节点自动生成 `node_key` 并等待审批；
  在 hub 上执行 `abx hub pending` 查看申请，再执行 `abx hub approve <节点id>`，节点会自动拿到 token 上线
  （无需手工复制 token 或 shared_secret）。Linux node 默认 cookie sink，macOS node 默认 cookie source。
- 查看状态与排错：`abx hub nodes`、`abx status`、`abx doctor`（均支持 `--json`）。
- 连接另一台机器的 Chrome：`abw --node <节点id[:port]> open https://example.com`，展开为本地转发 +
  `--cdp <本地端口> --pin-tab`；目标 Chrome 需先打开 `chrome://inspect/#remote-debugging` 并开启
  「Allow remote debugging」（端口缺省取配置 `remote.port` / 9222）。也可用
  `abx connect --node <节点id> --local 127.0.0.1:9222` 手动建立端口转发。
- 本机 Chrome：`abw --remote open https://example.com` 展开为 `--cdp 9222 --pin-tab`。

### 排错

- `abx doctor`：检查 agent-browser / agentcookie 二进制、sidecar / state 新鲜度、systemd/LaunchAgent、注册表、节点网络与 skill。
- `abx status`：查看 state / sidecar 摘要、managed session 数与最后注入时间。
- `abx agentcookie version`：确认托管的 agentcookie 可用（找不到时运行 `abx init`）。

### 局限

- 只同步 cookie：不包含 localStorage / IndexedDB / 缓存；`--state` 只在浏览器首次启动时加载。
- DBSC（设备绑定会话凭据）站点（如 Google）无法通过复制 cookie 获得登录态。
- cookie source / sink 与节点网络由管理员通过 `abx init` 统一部署：Linux / hub 默认 cookie sink，macOS node 默认 cookie source。
"#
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

/// 尝试从已安装的 agent-browser 包目录读取官方 stub（`skills/agent-browser/SKILL.md`）。
#[must_use]
pub fn find_official_stub(loaded: &LoadedConfig) -> Option<String> {
    let browser = AgentBrowser::resolve(loaded).ok()?;
    let exe = browser.path();
    let ancestors = exe.ancestors().take(5).map(Path::to_path_buf);
    for ancestor in ancestors {
        let candidate = ancestor.join("skills").join("agent-browser").join("SKILL.md");
        if let Ok(text) = std::fs::read_to_string(&candidate)
            && !text.trim().is_empty()
        {
            return Some(text);
        }
    }
    None
}

/// 返回 `abx skill install` 将写入的完整 skill 内容（只读，不创建/修改文件）。
///
/// 优先使用已安装 agent-browser 包自带的 `skills/agent-browser/SKILL.md`，否则使用内置 stub；
/// 再统一改名为 `abw` 并追加「abx 扩展」章节，保证与安装结果一致且随 CLI 版本更新。
///
/// # Errors
///
/// skill 名非法时返回错误。
pub fn show(loaded: &LoadedConfig, name: Option<&str>) -> Result<SkillShowOutcome> {
    let name = name.unwrap_or(DEFAULT_SKILL_NAME).to_string();
    validate_skill_name(&name)?;
    let official = find_official_stub(loaded);
    let source = if official.is_some() { "agent-browser" } else { "builtin" };
    let content = transform_skill(official.as_deref().unwrap_or(BUILTIN_STUB), &name);
    Ok(SkillShowOutcome {
        path: skill_file_path(loaded, &name),
        name,
        source: source.to_string(),
        content,
    })
}

/// 安装 skill：读取官方 stub（或内置副本）→ 改版 → 备份旧文件（若有）→ 写入。
///
/// # Errors
///
/// skill 名非法、已存在且未 `--force`、读写文件失败时返回错误。
pub fn install(
    loaded: &LoadedConfig,
    opts: &SkillInstallOptions,
    stub_override: Option<&str>,
    sys: &dyn System,
) -> Result<SkillOutcome> {
    let name = opts.name.clone().unwrap_or_else(|| DEFAULT_SKILL_NAME.to_string());
    validate_skill_name(&name)?;
    let stub = stub_override
        .map(str::to_string)
        .or_else(|| find_official_stub(loaded))
        .unwrap_or_else(|| BUILTIN_STUB.to_string());
    let content = transform_skill(&stub, &name);
    let path = skill_file_path(loaded, &name);
    let existing = sys.read_to_string(&path)?;
    if existing.is_some() && !opts.force {
        return Err(anyhow!("skill 已存在：{}（使用 --force 覆盖并备份旧文件）", path.display()));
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
        changed: existing.as_deref() != Some(content.as_str()),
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
                name,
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
    Ok(SkillOutcome { name, path, changed: true, backup: None, restored_from: None, dry_run })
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
    fn transform_replaces_agent_browser_once_and_keeps_skill_name() {
        let stub = "---\nname: agent-browser\ndescription: test\nallowed-tools: Bash(agent-browser:*)\n---\n\n# agent-browser\n\nrun `agent-browser open https://x` and `agent-browser skills get core`\n";
        let out = transform_skill(stub, "agent-browser");
        assert!(out.starts_with("---\nname: agent-browser\n"));
        assert!(!out.contains("---\n---"), "frontmatter 不应出现重复结束线：{out}");
        assert!(out.contains("allowed-tools: Bash(abw:*)"));
        assert!(out.contains("run `abw open https://x`"));
        assert!(out.contains("abw skills get core"));
        assert!(!out.contains("abw-abw"));
        assert!(!out.contains("Bash(agent-browser:*)"));
        assert!(!out.contains("`agent-browser "));
        assert!(out.contains(EXTENSION_HEADING));
    }

    #[test]
    fn custom_skill_name_rewrites_frontmatter_name() {
        let stub = "---\nname: agent-browser\ndescription: d\n---\nbody agent-browser\n";
        let out = transform_skill(stub, "my-skill");
        assert!(out.starts_with("---\nname: my-skill\n"));
        assert!(out.contains("body abw"));
        // 扩展章节中的 abw 不会被破坏
        assert!(out.contains(EXTENSION_HEADING));
        assert!(out.contains("abw --session \"$SESSION\" open"));
    }

    #[test]
    fn stub_without_frontmatter_gets_one() {
        let out = transform_skill("plain agent-browser text\n", "demo");
        assert!(out.starts_with("---\nname: demo\n---\n\nplain abw text"));
    }

    #[test]
    fn extension_mentions_required_keywords() {
        let ext = extension_section();
        for kw in [
            "默认",
            "--no-cookie-sync",
            "ABX_NO_COOKIE_SYNC=1",
            "SESSION=\"$(abw session id --scope worktree)\"",
            "--session \"$SESSION\"",
            "abx watch",
            "abx inject --session",
            "--dry-run",
            "abx hub approve",
            "abw --node",
            "abw --remote",
            "chrome://inspect/#remote-debugging",
            "abx doctor",
            "abx status",
            "localStorage",
            "DBSC",
        ] {
            assert!(ext.contains(kw), "扩展章节缺少 {kw}");
        }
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
    fn show_returns_transformed_content_without_writing() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let out = show(&loaded, None).unwrap();
        assert_eq!(out.name, "agent-browser");
        assert_eq!(out.source, "builtin");
        assert_eq!(out.path, skill_file_path(&loaded, "agent-browser"));
        assert!(out.content.starts_with("---\nname: agent-browser\n"));
        assert!(out.content.contains("abw skills get core"));
        assert!(out.content.contains("abx init --as hub"));
        assert!(out.content.contains("abx hub approve"));
        assert!(out.content.contains(EXTENSION_HEADING));
        assert!(!out.path.exists(), "show 不应写文件");

        let custom = show(&loaded, Some("my-abw")).unwrap();
        assert_eq!(custom.name, "my-abw");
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
        assert!(
            install(
                &loaded,
                &SkillInstallOptions::default(),
                Some("---\nname: agent-browser\n---\nx"),
                &sys
            )
            .is_err()
        );
        // dry-run 不写文件
        let dry = install(
            &loaded,
            &SkillInstallOptions { force: true, dry_run: true, ..SkillInstallOptions::default() },
            Some("---\nname: agent-browser\n---\nagent-browser x"),
            &sys,
        )
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(sys.read_to_string(&target).unwrap().as_deref(), Some("OLD CONTENT"));
        // 实际安装：备份旧文件
        let out = install(
            &loaded,
            &SkillInstallOptions { force: true, ..SkillInstallOptions::default() },
            Some("---\nname: agent-browser\n---\nagent-browser x"),
            &sys,
        )
        .unwrap();
        assert!(out.changed);
        let backup = out.backup.unwrap();
        assert_eq!(sys.read_to_string(&backup).unwrap().as_deref(), Some("OLD CONTENT"));
        assert!(sys.read_to_string(&target).unwrap().unwrap().contains("abw x"));
        // 卸载：恢复备份
        let removed = uninstall(&loaded, None, false, &sys).unwrap();
        assert!(removed.changed);
        assert_eq!(removed.restored_from.as_deref(), Some(backup.as_path()));
        assert_eq!(sys.read_to_string(&target).unwrap().as_deref(), Some("OLD CONTENT"));
    }

    #[test]
    fn uninstall_without_backup_removes_file() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::new();
        let target = skill_file_path(&loaded, "demo");
        sys.write_file(&target, "ABX SKILL", 0o644).unwrap();
        let out = uninstall(&loaded, Some("demo"), false, &sys).unwrap();
        assert!(out.changed);
        assert!(!sys.exists(&target));
        let again = uninstall(&loaded, Some("demo"), false, &sys).unwrap();
        assert!(!again.changed);
    }
}
