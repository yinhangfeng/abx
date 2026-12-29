//! - `abx skill show` 输出随 CLI 发布、写在 `crates/abx/skills/abx/SKILL.md` 的 **abx 自身 skill**（只读、不安装）。
//! - `abw skill install` / `abw skill uninstall`（以及 `abx init` / `abx uninstall`）管理与 `abw` 配套的
//!   **改版 agent-browser skill**：读取已安装 agent-browser 包的官方 `skills/agent-browser/SKILL.md`
//!   （找不到时用内置副本），把 `agent-browser` 替换为 `abw` 并追加「abx 扩展」章节，默认覆盖写入
//!   `~/.agents/skills/agent-browser/SKILL.md`。

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde::Serialize;

use crate::agent_browser::AgentBrowser;
use crate::config::LoadedConfig;
use crate::sync::unix_now;
use crate::system::System;

/// abx 自身 skill 的名字（只通过 `abx skill show` 输出，不安装到全局）。
pub const ABX_SKILL_NAME: &str = "abx";
/// 随 CLI 编译进二进制的 abx 自身 skill 正文。
pub const EMBEDDED_ABX_SKILL: &str = include_str!("../skills/abx/SKILL.md");
/// 改版 agent-browser skill 的默认安装目录名。
pub const DEFAULT_SKILL_NAME: &str = "agent-browser";
/// 改版 skill 追加章节的标题（用于识别与测试）。
pub const EXTENSION_HEADING: &str = "## abx 扩展";
/// 改版 skill 的托管标记；`doctor` / `status` 用它判断安装的是 abw 改版 skill。
pub const SKILL_MARKER: &str = "<!-- managed by abx -->";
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
    /// uninstall 时因文件不属于 abx 管理而保留，未删除。
    pub preserved_unmanaged: bool,
}

/// 查看 abx 自身 skill 内容的结果（不写文件、不安装）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillShowOutcome {
    /// skill 名（固定为 `"abx"`）。
    pub name: String,
    /// 内容来源（固定为 `"embedded"`，随 CLI 版本发布）。
    pub source: String,
    /// 完整 SKILL.md 内容。
    pub content: String,
}

/// 改版 agent-browser skill 的安装选项。
#[derive(Debug, Clone, Copy, Default)]
pub struct SkillInstallOptions {
    /// 覆盖已有同名 skill（先备份）。
    pub force: bool,
    /// 只展示动作，不写文件。
    pub dry_run: bool,
}

/// 改版 agent-browser skill 的预览内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbwSkillPreview {
    /// skill 名（默认 `agent-browser`）。
    pub name: String,
    /// 底稿来源：`"agent-browser"` 或 `"builtin"`。
    pub source: String,
    /// 改版后的完整 SKILL.md 内容。
    pub content: String,
}

/// 返回 `abx skill show` 展示的 abx 自身 skill（只读，不创建/修改文件）。
#[must_use]
pub fn show() -> SkillShowOutcome {
    SkillShowOutcome {
        name: ABX_SKILL_NAME.to_string(),
        source: "embedded".to_string(),
        content: EMBEDDED_ABX_SKILL.to_string(),
    }
}

/// 把官方 agent-browser skill 改版为 `abw` 版并追加「abx 扩展」章节。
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
    r#"## abx 扩展（跨节点 cookie 同步）

本节由 `abx` 追加。`abw` 是 agent-browser 的 wrapper：`--state node:<source-uid>` 为新建受管 session 刷新该远端 source
快照并一次性注入 `--state <statePath>`；`--profile node:<source-uid>` 自动创建并持久化托管 Chrome profile（默认目录
`~/.local/share/abx/profiles/node/<source-uid>`），启动前用最新快照静默 bootstrap、实际向 agent-browser 传 `--profile <路径>`，
运行中由 watcher 增量注入；省略时不注入任何远端 Cookie。同机使用本机 Chrome 登录态请直接用 agent-browser 原生
`--profile <name|path>`，不要通过 abx 复制本机 Cookie。

### Cookie 来源、同步与关闭

- 跨节点来源用 `node:` 命名空间显式选择（`node:` 前缀由 abw 消费，不透传给 agent-browser）：
  - `--state node:<source-uid>`：一次性使用 sink 上该 source 的快照（sidecar），刷新后注入原生 `--state ~/.cache/abx/states/<source-uid>.json`（显式 uid 始终用稳定路径），不创建持久 profile。无快照退出 1；刷新失败默认告警并剥离 `--state` 继续，`--strict-cookie-sync` 退出 1。
  - `--profile node:<source-uid>`：使用自动创建（0700）并持久化的托管 Chrome profile `<data_dir>/profiles/node/<source-uid>`（默认 `~/.local/share/abx/profiles/node/<source-uid>`，`ABX_DATA_DIR` 可覆盖，拒绝符号链接/非目录）。实际向 agent-browser 传 `--profile <绝对路径>`；启动前用最新 state 静默执行 `state load` bootstrap，运行中由 `abx watch` 通过 CDP 增量注入；远端同名 Cookie 覆盖本地，本地独有 Cookie 与非 Cookie 数据保留，远端删除不自动传播。活跃 session 必须保持同一 profile；另一活跃 session 占用同 profile、切换 profile、改用 `--state` 接管，或直接切到外部目标/原生 profile 都会被拒绝（退出码 2，需先 close）；`--state` 还要求活跃 session 的来源可证明：换 source 或注册表没有来源记录（`--cdp`/原生 profile/旧版本启动）同样退出 2；同一 session 复用同一 profile 时不重复 bootstrap。无法确认活跃 session（`session list` 查询失败）或注册表不可读时 fail-closed 退出 2，避免同一 profile 被并发启动。未指定 `--session` 时按 agent-browser 默认 session `default` 记录归属，watcher 同样可增量注入；活跃会话上执行 `--no-cookie-sync` 会保留归属但把 cookieSync 置 false，之后在同一 session 再用 `--state`/`--profile node:<uid>` 会恢复为 true。无快照/刷新失败非 strict 告警后用本地/空 profile 继续，bootstrap 失败非 strict 告警继续，strict 均退出 1。
  - 两者互斥；省略节点选择器时不注入任何远端 Cookie，也不再默认使用首个/默认 source；此时普通命令不写注册表，只有当该 session 已有托管归属且确认已不活跃时才清理归属。
  - 其他 `--profile <name|path>` 原样透传给 agent-browser 作为本机 Chrome profile；与 `--state node:` / `--profile node:` 互斥。`default`、`@local` 与本机 `[node].id` 会被拒绝；旧 `--cookie-source` 选项与 `ABX_COOKIE_SOURCE` 环境变量已移除并提示迁移（退出码 2）。
- 刷新时机与安全：显式 `--state node:` / `--profile node:` 会刷新对应 source 快照；state 权限 `0600`（目录 `0700`），托管 profile 目录 `0700`，错误/日志不打印 Cookie 值。默认 source 的兼容 state 为 `~/.cache/abx/state.json`；显式节点选择器与其他 source 的 state 为 `~/.cache/abx/states/<source-uid>.json`。两种显式节点模式的注册表均记录稳定 uid `cookieSource=<source-uid>`；profile 模式另记 `profile="node:<source-uid>"`。默认 `abx watch` / `abx inject --all-managed` 扫描全部 source 并按每条 managed session 的 `cookieSource` 精确注入（已知失败记 `source-unavailable`，未知来源记 `other-source`）；`--source <source-uid>` 保持单 source 模式。
- 跨节点链路：source 节点（macOS 默认 source；Linux 需显式 `--cookie-sync source`）的常驻 source worker 在 `send_cookie=on` 授权后，通过 abx 内置 Chrome Cookie 读取器读取本机 Chrome，经节点网络加密推送快照到 sink 的 sidecar；`abw` 自身不读取本机 Chrome。`send_cookie=off` 仍是出站边界。
- 同机使用 Chrome 登录态：使用 agent-browser 原生 `--profile <name|path>`（复制本机 Chrome profile 为临时只读快照，可用于独立 session；`abw` 原样透传），或 `--cdp <port|url>`/`--auto-connect` 连接运行中的 Chrome。原生 profile 不触发远端 Cookie 注入。
- 关闭同步：`abw --no-cookie-sync open ...`；不读取/刷新/不注入 `--state`，该 session 记为 `disabled`；session 活跃或
  活跃状态未知时保留已有 `cookieSource`/`profile`，之后在同一 session 再用 `--state`/`--profile node:<uid>` 即恢复同步。
  与 `--state node:<source-uid>` / `--profile node:<source-uid>` / `--strict-cookie-sync` / 外部目标互斥。
  `ABX_NO_COOKIE_SYNC` 已移除：设置后仅打印一次提示，不再影响行为。
- 自己管理 state：显式传 `--state <file>` 或设置 `AGENT_BROWSER_STATE` 时 abw 不覆盖、不刷新（也不会被 watcher 注入）；不能与 CLI Cookie 参数同时使用。
- `--strict-cookie-sync`：state 快照同步失败时直接退出 1（默认只告警并继续启动）；仅 managed Cookie 模式有效，未指定节点选择器时提示已忽略。
- 查询：`abw cookie-sources [--json]` 查看 sink 上可用 source（`SOURCE_UID` 列，供 `--state node:<source-uid>` / `--profile node:<source-uid>` 选择）与 `ABX_DEFAULT`（只影响未指定 `--source` 的 `abx sync/watch/inject` 及旧 session）；`abw nodes [--hub <HUB>] [--all] [--json]` 查询可连接节点 Chrome，`COOKIE` 列显示该节点在 sink 上是否有快照。

### session 规范

- 默认沿用 agent-browser 自己的 session。需要自动按 worktree 隔离 session 时，在命令中加 `--session-scope worktree`（或设置 `ABX_SESSION_SCOPE=worktree`；也支持 `cwd`、`git-root`，`off` 显式关闭）：

  ```bash
  abw --session-scope worktree open https://example.com
  ```

- 开启后若未显式传 `--session` / `AGENT_BROWSER_SESSION`，abw 会通过 agent-browser 的 `session id --scope <scope> --prefix abw-<scope>` 生成 session id（如 `abw-worktree-<hash>`）并自动注入 `--session <id>`；显式 `--session <name>` 或 `AGENT_BROWSER_SESSION` 优先级更高。
- 推导失败或返回空/非法 id 时告警并回退默认 session（未隔离）；`--no-cookie-sync` / 显式 `--state` / 外部 Chrome 目标下仍套用 session 隔离，但分别记为 disabled / external 且不注入 Cookie。
- 后续所有命令继续带同一个 `--session-scope`（或使用同一个 `--session`），`abx watch` 才能把新 cookie 增量注入到这个活跃 session。

### 什么时候不要同步

- 测试账号、公开浏览、临时验证等不需要登录态的场景：使用 `--no-cookie-sync`。
- 同机 Chrome 登录态：用 agent-browser 原生 `--profile <name|path>`（如 `abw --profile Default --session <name> open <url>`）或 `--cdp <port|url>`/`--auto-connect` 连接运行中的 Chrome。
- 外部 Chrome 目标（`--cdp <port|url>`、`--cdp node://...`、`--auto-connect`）：连接已有浏览器，不导出/不注入 Cookie，也不新起浏览器，session 记为 `external`，永不注入。三者最多选一种，且不能与任何 Cookie 参数或显式 `--state` 同时使用（CLI 冲突退出码 2）。`--pin-tab`/`--no-pin-tab` 原样透传，是否固定 tab 由使用者决定。`--remote` / `--node` 已移除：本机改用 `--cdp <port>` 或 `--auto-connect`，节点改用 `--cdp node://<id>`。

### 运行中刷新 cookie

- 跨节点快照在 sink 上由 `abx watch` 增量刷新：默认 watcher 监听默认/旧 sidecar 与全部 source sidecar，给活跃且 `cookieSource` 匹配的 `managed` session 注入（含 `--state node:` 与 `--profile node:` 创建的 session）；`abx watch --source <source-id>` 只监听并匹配单个 source。同机原生 `--profile` 是 agent-browser 的 profile 快照，不会因 Chrome 后续变化自动同步；托管 `--profile node:` 则会随远端快照在启动时 bootstrap 并由 watcher 增量更新。
- 手动注入一次：`abx inject --session <name>`、`abx inject --cdp <url>`、`abx inject --all-managed`；
  加 `--dry-run`（`abx watch --dry-run`）只列出将注入的 session 与跳过原因，不发 CDP。

### 首次接入与节点网络

- 固定地址机器（通常 Linux 服务器）初始化 hub：`abx init --as hub`。默认监听 `0.0.0.0:7940`，并默认启用
  cookie sink（由 `abx hub` 自身监听 `127.0.0.1:9998` 并安装 `abx watch`）；跨机访问需放行 TCP 7940（协议为明文，仅用于可信局域网 / WireGuard）。
- 其他机器先在本地初始化为 node（默认角色，无需 `--hub`）：`abx init --as node`；
  再单独连接一个或多个 hub：`abx node hub add <hub-host>[:<port>]`（省略端口默认 7940；先握手读取 hub 当前显示名与稳定 uid，无需本地别名）。节点自动生成 `node_key` 并等待审批；
  在 hub 上执行 `abx hub pending` 查看申请，再执行 `abx hub approve <节点id>`，节点会自动拿到 token 上线
  （无需手工复制 token 或 shared_secret）。Linux node 默认 cookie sink（内置 9998 sink + `abx watch`），也可用 `abx init --as node --cookie-sync source` 显式作为 source；macOS node 默认 cookie source
  （两者均由 abx 内置 Chrome Cookie 读取器读取本机 Chrome，`abx node` 内置 worker 加密推送，不安装外部服务）。添加 hub 默认仅入网，不同步登录态。
  只有用户明确授权向指定目标共享登录态时，才在源节点用 `abx node peer list` 核对目标名称，
  再执行 `abx node peer set <名称> --send-cookie on`（macOS source 首次开启时会在交互终端自动触发一次钥匙串授权；Linux source 不会强制弹密码，可用 `abx cookie setup-keychain` 验证；也可单独运行 `abx cookie setup-keychain`）；也可用 `abx node peer add <目标名> <hub>/<节点id>` 添加其他节点，
  用 `abx node peer set <目标名> --send-cookie on|off --allow-chrome on|off` 调整出站 cookie / 入站 Chrome 权限，
  `abx node peer on|off|remove <目标名>` 启停或删除。本机 Chrome 入站策略用 `abx node chrome-access [all|allowlist]` 查看/设置（默认 `all`）；
  `allowlist` 时仅放行已启用 `--allow-chrome on` 的来源节点。多个 source 推同一 sink 时各 source 快照独立保存；首个成功推送者仍记录为
  `~/.agentcookie/sources/default`（只影响未指定 `--source` 的 `abx sync/watch/inject` 及旧 session），`abw` 则用 `--state node:<source-uid>` 或 `--profile node:<source-uid>` 显式选择（省略不注入）
  （source 以稳定 uid 上报；旧版显示名默认 source 会在升级后首次认证推送时自动迁移为 uid），`abx sync|watch|inject` 支持 `--source`。
- 查看状态与排错：`abx hub nodes`、`abx status`、`abx doctor`（均支持 `--json`）。
- 连接另一台机器的 Chrome：`abw --cdp node://<节点id>[:port] open https://example.com`，展开为本地转发 +
  `--cdp <本地端口>`（不自动加 `--pin-tab`，需要固定 tab 时自行追加）；目标 Chrome 需先打开 `chrome://inspect/#remote-debugging` 并开启
  「Allow remote debugging」（端口缺省取配置 `remote.port` / 9222）。目标节点若为 `chrome_access = "allowlist"`，需先在目标节点
  用 `abx node peer add <来源节点> <hub>/<来源节点> --allow-chrome on` 放行来源（`abw --cdp node://` / `abx connect` 会自动申请一次性 grant）。
  也可用 `abx connect --node <节点id> --local 127.0.0.1:9222` 手动建立端口转发。先可用 `abw nodes --all` 查看节点在线/允许/监听状态。
- 本机已运行 Chrome：`abw --cdp 9222 open https://example.com`（原生透传；连接原浏览器，不注入 Cookie、不新起浏览器）；需要固定 tab 时自行加 `--pin-tab`。

### 排错

- `abx doctor`：检查 agent-browser、内置 Chrome Cookie 读取环境（仅 source 节点跨节点推送需要）、默认 source sidecar / state 新鲜度、systemd/LaunchAgent、注册表、节点网络与 skill。
- `abx status`：查看 state / sidecar 摘要、managed session 数与最后注入时间。
- `abx cookie setup-keychain`：验证 Chrome Cookie 导出并处理授权：macOS source 节点一次性钥匙串授权（输入登录密码）；Linux source 节点无需登录密码，直接验证当前 Secret Service/keyring 可读并导出（v11 需要已解锁的 GNOME Keyring/libsecret，v10/basic 无需 keyring；KDE KWallet 暂不支持）。`abx agentcookie setup` 仅保留为弃用兼容别名。
- 同机 Chrome 登录态没进新浏览器：确认使用 agent-browser 原生 `--profile <name|path>`（如 `abw --profile Default --session <name> open <url>`；不要误写成 `--profile node:<source-uid>`，后者是托管远端 profile），用 `abw profiles` 查看可用 profile；`--cdp`/`--auto-connect` 连接已有 Chrome，不注入 Cookie，不能验证新浏览器登录态。跨节点登录态缺失先运行 `abx doctor` / `abx status --json` 检查 source worker、sidecar 与 state，并确认启动时显式指定 `abw --state node:<source-uid>` 或 `abw --profile node:<source-uid>`（省略不会注入）。

### 局限

- 只同步 cookie：不包含 localStorage / IndexedDB / 缓存；`--state node:` 只在浏览器首次启动时加载。跨节点 sink 的 state 作为缓存保留在 `~/.cache/abx`，下一次 sync 覆盖，不随浏览器退出删除（`abx uninstall` 保留数据与缓存）。`--profile node:` 的托管 profile 持久化在 data 目录，启动前 bootstrap 最新快照且 watcher 通过 CDP 合并更新，远端同名 Cookie 覆盖本地、本地独有 Cookie 与非 Cookie 数据保留，远端删除不会自动传播；`abx uninstall` 不删除 profile。同机原生 `--profile` 使用 agent-browser 自己复制的 profile 只读快照，不会持续同步 Chrome 后续变化，也不能跨机器使用。
- DBSC（设备绑定会话凭据）站点（如 Google）无法通过复制 cookie 获得登录态（新起浏览器即使带 Cookie 也可能需要重新登录）。
- cookie source / sink 与节点网络由管理员通过 `abx init` 统一部署：Linux / hub 默认 cookie sink，macOS node 默认 cookie source；Linux 可显式 `--cookie-sync source`（只读取本机 Google Chrome 默认 profile（Linux 数据库位于 `$XDG_CONFIG_HOME/google-chrome/Default/Cookies`，默认 `~/.config/google-chrome/...`；v10 用 `peanuts`，v11 用 Secret Service；KDE KWallet 暂不支持））；快照经节点网络加密推送，无 agentcookie 远程同步或 `shared_secret`。不同 node 的稳定 uid 不同，显示名重复不会共用 sink 的 source 目录；旧版按显示名目录保留，默认指针随首次新 uid 推送迁移。

<!-- managed by abx -->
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

/// 预览将安装给 `abw` 的改版 agent-browser skill 内容（不写文件）。
#[must_use]
pub fn preview_abw_skill(loaded: &LoadedConfig) -> AbwSkillPreview {
    let official = find_official_stub(loaded);
    let source = if official.is_some() { "agent-browser" } else { "builtin" };
    let content = transform_skill(official.as_deref().unwrap_or(BUILTIN_STUB), DEFAULT_SKILL_NAME);
    AbwSkillPreview { name: DEFAULT_SKILL_NAME.to_string(), source: source.to_string(), content }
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

/// 从已安装的 agent-browser 包读取官方 `skills/agent-browser/SKILL.md`。
///
/// 同时检查 PATH 解析出的符号链接路径与其 canonicalize 后的真实路径，兼容 nvm 布局。
#[must_use]
pub fn find_official_stub(loaded: &LoadedConfig) -> Option<String> {
    let browser = AgentBrowser::resolve(loaded).ok()?;
    let exe = browser.path();
    let canonical = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    for base in [exe.to_path_buf(), canonical] {
        for ancestor in base.ancestors() {
            let candidate = ancestor.join("skills").join("agent-browser").join("SKILL.md");
            if let Ok(text) = std::fs::read_to_string(&candidate)
                && !text.trim().is_empty()
            {
                return Some(text);
            }
        }
    }
    None
}

/// 安装改版 agent-browser skill：读取官方 stub（或内置副本）→ 改版 → 备份旧文件（若有）→ 写入。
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
    let name = DEFAULT_SKILL_NAME.to_string();
    validate_skill_name(&name)?;
    let stub = stub_override
        .map(str::to_string)
        .or_else(|| find_official_stub(loaded))
        .unwrap_or_else(|| BUILTIN_STUB.to_string());
    let content = transform_skill(&stub, &name);
    validate_skill_content(&content)?;
    let path = skill_file_path(loaded, &name);
    let existing = sys.read_to_string(&path)?;
    if existing.is_some() && !opts.force {
        return Err(anyhow!("skill 已存在：{}（使用 --force 覆盖并备份旧文件）", path.display()));
    }
    if existing.as_deref() == Some(content.as_str()) {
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
        changed: true,
        backup,
        restored_from: None,
        dry_run: opts.dry_run,
        preserved_unmanaged: false,
    })
}

/// 卸载改版 skill：有 `SKILL.md.bak.*` 备份时恢复最新一份，否则删除 `SKILL.md`。
///
/// # Errors
///
/// 读目录、读备份或写删文件失败时返回错误。
pub fn uninstall(loaded: &LoadedConfig, dry_run: bool, sys: &dyn System) -> Result<SkillOutcome> {
    let name = DEFAULT_SKILL_NAME.to_string();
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
    if sys.read_to_string(&path)?.is_some_and(|text| !text.contains(SKILL_MARKER)) {
        return Ok(SkillOutcome {
            name,
            path,
            changed: false,
            backup: None,
            restored_from: None,
            dry_run,
            preserved_unmanaged: true,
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
    fn abx_skill_is_embedded_and_not_installed() {
        assert!(EMBEDDED_ABX_SKILL.starts_with("---\nname: abx\n"));
        assert!(!EMBEDDED_ABX_SKILL.contains("---\n---"), "frontmatter 不应有重复结束线");
        assert!(EMBEDDED_ABX_SKILL.contains(
            "description: Set up and operate abx node networks (hub/node), Chrome cookie sync, and remote Chrome through abw."
        ));
        assert!(
            EMBEDDED_ABX_SKILL
                .contains("allowed-tools: Bash(abx:*), Bash(abw:*), Bash(npm:*), Bash(ssh:*)")
        );
        assert!(EMBEDDED_ABX_SKILL.contains(SKILL_MARKER));
        for kw in [
            "## 接通机器（安装 → hub → node → 审批）",
            "## 使用已接通的链路",
            "## 诊断",
            "## 边界",
            "完成标准：",
            "npm install -g abx-cli",
            "abx init --as hub",
            "abx init --as node",
            "abx node hub add",
            "abx node peer set <peer-name> --send-cookie on",
            "abx node peer",
            "abx node chrome-access",
            "abx hub approve",
            "abw --cdp node://",
            "chrome://inspect/#remote-debugging",
            "abx doctor",
            "localStorage",
            "DBSC",
        ] {
            assert!(EMBEDDED_ABX_SKILL.contains(kw), "abx skill 缺少 {kw}");
        }
        let out = show();
        assert_eq!(out.name, "abx");
        assert_eq!(out.source, "embedded");
        assert_eq!(out.content, EMBEDDED_ABX_SKILL);
    }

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
        assert!(out.contains(SKILL_MARKER));
        for kw in ["abx node peer list", "abx node peer set", "abx node chrome-access"] {
            assert!(out.contains(kw), "abx 扩展段缺少 {kw}");
        }
        assert!(!out.contains("abx node cookie"), "扩展段不应再提及已删除的 abx node cookie");
        assert!(
            !out.contains("abx node hub cookie"),
            "扩展段不应再提及已删除的 abx node hub cookie"
        );
    }

    #[test]
    fn custom_skill_name_rewrites_frontmatter_name() {
        let stub = "---\nname: agent-browser\ndescription: d\n---\nbody agent-browser\n";
        let out = transform_skill(stub, "my-skill");
        assert!(out.starts_with("---\nname: my-skill\n"));
        assert!(out.contains("body abw"));
        // 扩展章节中的 abw 不会被破坏
        assert!(out.contains(EXTENSION_HEADING));
        assert!(out.contains("abw --session-scope worktree open https://example.com"));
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
            "不再默认使用首个/默认 source",
            "--state node:<source-uid>",
            "--profile node:<source-uid>",
            "--profile <name|path>",
            "abw cookie-sources",
            "abw nodes",
            "send_cookie=off",
            "0600",
            "--no-cookie-sync",
            "ABX_NO_COOKIE_SYNC",
            "已移除",
            "--session-scope",
            "ABX_SESSION_SCOPE=worktree",
            "abw --session-scope worktree open",
            "abx watch",
            "abx inject --session",
            "--dry-run",
            "abx hub approve",
            "abw --cdp node://",
            "abw --cdp 9222",
            "chrome://inspect/#remote-debugging",
            "abx doctor",
            "abx status",
            "localStorage",
            "DBSC",
            SKILL_MARKER,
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
            &SkillInstallOptions { force: true, dry_run: true },
            Some("---\nname: agent-browser\n---\nagent-browser x"),
            &sys,
        )
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(sys.read_to_string(&target).unwrap().as_deref(), Some("OLD CONTENT"));
        // 实际安装：备份旧文件
        let out = install(
            &loaded,
            &SkillInstallOptions { force: true, dry_run: false },
            Some("---\nname: agent-browser\n---\nagent-browser x"),
            &sys,
        )
        .unwrap();
        assert!(out.changed);
        let backup = out.backup.unwrap();
        assert_eq!(sys.read_to_string(&backup).unwrap().as_deref(), Some("OLD CONTENT"));
        assert!(sys.read_to_string(&target).unwrap().unwrap().contains("abw x"));
        // 卸载：恢复备份
        let removed = uninstall(&loaded, false, &sys).unwrap();
        assert!(removed.changed);
        assert_eq!(removed.restored_from.as_deref(), Some(backup.as_path()));
        assert_eq!(sys.read_to_string(&target).unwrap().as_deref(), Some("OLD CONTENT"));
    }

    #[test]
    fn uninstall_without_backup_removes_managed_file() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::new();
        let target = skill_file_path(&loaded, "agent-browser");
        sys.write_file(&target, &format!("ABW SKILL\n{SKILL_MARKER}\n"), 0o644).unwrap();
        let out = uninstall(&loaded, false, &sys).unwrap();
        assert!(out.changed);
        assert!(!out.preserved_unmanaged);
        assert!(!sys.exists(&target));
        let again = uninstall(&loaded, false, &sys).unwrap();
        assert!(!again.changed);
    }

    #[test]
    fn uninstall_without_backup_preserves_unmanaged_file() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::new();
        let target = skill_file_path(&loaded, "agent-browser");
        sys.write_file(&target, "USER OWN SKILL", 0o644).unwrap();
        let dry = uninstall(&loaded, true, &sys).unwrap();
        assert!(!dry.changed);
        assert!(dry.preserved_unmanaged);
        let out = uninstall(&loaded, false, &sys).unwrap();
        assert!(!out.changed);
        assert!(out.preserved_unmanaged);
        assert_eq!(sys.read_to_string(&target).unwrap().as_deref(), Some("USER OWN SKILL"));
    }

    #[test]
    fn install_same_content_with_force_skips_backup_and_rewrite() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded_in(home.path());
        let sys = FakeSys::new();
        let stub =
            "---\nname: agent-browser\ndescription: d\n---\n\nagent-browser open https://x\n";
        let opts = SkillInstallOptions { force: true, dry_run: false };
        let first = install(&loaded, &opts, Some(stub), &sys).unwrap();
        assert!(first.changed);
        let again = install(&loaded, &opts, Some(stub), &sys).unwrap();
        assert!(!again.changed);
        assert!(again.backup.is_none());
        let dir = skill_file_path(&loaded, "agent-browser");
        let entries = sys.list_dir(dir.parent().unwrap()).unwrap();
        assert_eq!(entries, vec!["SKILL.md".to_string()], "{entries:?}");
    }

    #[test]
    fn validate_skill_content_requires_frontmatter_and_name() {
        assert!(validate_skill_content("---\nname: demo\ndescription: d\n---\nbody").is_ok());
        assert!(validate_skill_content("plain text").is_err());
        assert!(validate_skill_content("---\ndescription: d\n---\nbody").is_err());
        assert!(validate_skill_content("---\nname:   \n---\nbody").is_err());
    }
}
