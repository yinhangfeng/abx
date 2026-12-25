//! CLI 行为测试：`--help` / `--version` 契约、`abx sync` 与节点网络的端到端行为。

#![allow(clippy::similar_names)]

use std::collections::HashSet;
use std::fs;
use std::io::{BufRead as _, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rusqlite::Connection;

/// 在临时 HOME 内创建 `systemctl` / `launchctl` 假命令，避免 CLI 集成测试操作真实用户服务。
#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备数据失败即 panic")]
fn install_service_shims(home: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let bin = home.join(".abx-test-bin");
    fs::create_dir_all(&bin).unwrap();
    let script = "#!/bin/sh\n\
        {\n\
          printf '%s' \"$(basename \"$0\")\"\n\
          for arg in \"$@\"; do printf ' %s' \"$arg\"; done\n\
          printf '\\n'\n\
        } >> \"$HOME/.abx-test-commands.log\"\n\
        exit 0\n";
    for name in ["systemctl", "launchctl"] {
        let path = bin.join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    bin
}

/// 构造隔离环境的 `abx` 命令：HOME 指向临时目录，并清掉可能继承的 `ABX_*` / XDG / D-Bus 变量，
/// 同时用 PATH shim 隔离 `systemctl` / `launchctl`，防止测试触碰真实宿主的用户服务。
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备数据失败即 panic")]
fn abx(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_abx"));
    cmd.env("HOME", home);
    let runtime_dir = home.join(".abx-test-run");
    fs::create_dir_all(&runtime_dir).unwrap();
    cmd.env("XDG_RUNTIME_DIR", &runtime_dir);
    for key in [
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "ABX_CONFIG",
        "ABX_STATE_PATH",
        "ABX_SIDECAR_DB",
        "ABX_CACHE_DIR",
        "ABX_DATA_DIR",
        "ABX_AGENT_BROWSER",
        "ABX_AGENTCOOKIE",
        "ABX_AGENTCOOKIE_MIRROR",
        "ABX_AGENTCOOKIE_ASSET",
        "ABX_REMOTE_PORT",
        "ABX_WATCH_INTERVAL_MS",
        "ABX_NODE_ID",
        "ABX_NODE_LISTEN",
        "ABX_NODE_ADVERTISE",
    ] {
        cmd.env_remove(key);
    }
    #[cfg(unix)]
    {
        let bin = install_service_shims(home);
        let mut paths = vec![bin];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        cmd.env("PATH", std::env::join_paths(paths).unwrap());
    }
    // 测试默认用较短空闲回收，避免常驻转发器在临时 HOME 删除后继续存活。
    cmd.env("ABX_FORWARD_IDLE_SECS", "2");
    cmd
}

#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备数据失败即 panic")]
fn create_sidecar(path: &Path, rows: &[(&str, &str, &str, i64)]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE cookies (
            host_key TEXT, name TEXT, value TEXT, path TEXT,
            expires_utc INTEGER, is_secure INTEGER, is_httponly INTEGER,
            last_access_utc INTEGER, has_expires INTEGER, is_persistent INTEGER, samesite INTEGER
        );",
    )
    .unwrap();
    for (host, name, value, samesite) in rows {
        conn.execute(
            "INSERT INTO cookies (host_key, name, value, path, expires_utc, is_secure, \
             is_httponly, last_access_utc, has_expires, is_persistent, samesite) \
             VALUES (?, ?, ?, '/', CAST(13476619201693726 AS INTEGER), 1, 0, \
             CAST(13476619201693726 AS INTEGER), 0, 0, ?)",
            rusqlite::params![host, name, value, samesite],
        )
        .unwrap();
    }
}

#[test]
fn abx_help_lists_subcommands() {
    let out = Command::new(env!("CARGO_BIN_EXE_abx")).arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    for sub in [
        "init",
        "uninstall",
        "sync",
        "cookie",
        "watch",
        "inject",
        "agentcookie",
        "skill",
        "doctor",
        "status",
        "hub",
        "node",
        "connect",
    ] {
        assert!(stdout.contains(sub), "help 缺少子命令 {sub}: {stdout}");
    }
}

#[test]
fn abx_cookie_pull_help_lists_flags() {
    let out = Command::new(env!("CARGO_BIN_EXE_abx"))
        .args(["cookie", "pull", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    for flag in ["--node", "--hub", "--no-sync", "--json"] {
        assert!(stdout.contains(flag), "cookie pull help 缺少 {flag}: {stdout}");
    }
}

#[test]
fn abx_cookie_pull_rejects_empty_node_as_usage_error() {
    let out = Command::new(env!("CARGO_BIN_EXE_abx"))
        .args(["cookie", "pull", "--node", ""])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "stderr={}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn abx_cookie_pull_failure_uses_error_envelope() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path())
        .args(["cookie", "pull", "--node", "missing-source", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let value: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(value["ok"], false, "{stdout}");
    assert!(value["error"].as_str().is_some_and(|err| !err.is_empty()), "{stdout}");
}

#[test]
fn abx_version_prints_package_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_abx")).arg("--version").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.trim(), format!("abx {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn abw_help_lists_wrapper_flags() {
    let out = Command::new(env!("CARGO_BIN_EXE_abw")).arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--state node:<SOURCE_UID>"));
    assert!(stdout.contains("--profile node:<SOURCE_UID>"));
    assert!(stdout.contains("不再默认使用"));
    assert!(stdout.contains("首个 source"));
    assert!(stdout.contains("--no-cookie-sync"));
    assert!(stdout.contains("--cdp <PORT|URL>"));
    assert!(stdout.contains("node://"));
    assert!(stdout.contains("--session-scope"));
    assert!(stdout.contains("worktree|cwd|git-root|off"));
    assert!(stdout.contains("ABX_SESSION_SCOPE"));
}

#[cfg(unix)]
#[test]
fn abw_help_prints_agent_browser_help_then_extension() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let fake = home.path().join("fake-agent-browser");
    fs::write(
        &fake,
        "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then printf 'FAKE_AGENT_BROWSER_HELP\\n'; exit 0; fi\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    for flag in ["--help", "-h"] {
        let out = abw(home.path()).env("ABX_AGENT_BROWSER", &fake).arg(flag).output().unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let browser_pos = stdout
            .find("FAKE_AGENT_BROWSER_HELP")
            .unwrap_or_else(|| panic!("缺少 agent-browser 帮助: {stdout}"));
        let ext_pos =
            stdout.find("--- abw 扩展 ---").unwrap_or_else(|| panic!("缺少 abw 扩展: {stdout}"));
        assert!(browser_pos < ext_pos, "agent-browser 帮助应在扩展之前: {stdout}");
        assert!(stdout.contains("--cdp node://"), "{stdout}");
        assert!(!home.path().join(".cache/abx/state.json").exists(), "--help 不应刷新 state");
        assert!(!home.path().join(".cache/abx/sessions.json").exists(), "--help 不应写注册表");
        assert!(out.stderr.is_empty(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn abw_version_prints_package_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_abw")).arg("--version").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.trim(), format!("abw {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn sync_json_without_sidecar_is_ok_and_not_rebuilt() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).args(["sync", "--json"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["ok"], true);
    let expected_state = home.path().join(".cache/abx/state.json");
    let expected_sidecar = home.path().join(".agentcookie/cookies-plain.db");
    assert_eq!(json["data"]["statePath"], serde_json::json!(expected_state));
    assert_eq!(json["data"]["sidecarDb"], serde_json::json!(expected_sidecar));
    assert_eq!(json["data"]["rebuilt"], false);
    assert!(json["data"]["stats"].is_null());
    assert!(!expected_state.exists());
}

#[test]
fn sync_json_builds_state_then_reports_up_to_date() {
    let home = tempfile::tempdir().unwrap();
    let sidecar = home.path().join(".agentcookie/cookies-plain.db");
    create_sidecar(
        &sidecar,
        &[(".example.com", "sid", "abc", 1), ("example.com", "__Host-x", "y", 0)],
    );
    let first_out = abx(home.path()).args(["sync", "--json"]).output().unwrap();
    assert!(first_out.status.success(), "stderr: {}", String::from_utf8_lossy(&first_out.stderr));
    let first: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&first_out.stdout).trim()).unwrap();
    assert_eq!(first["ok"], true);
    assert_eq!(first["data"]["rebuilt"], true);
    assert_eq!(first["data"]["stats"]["total"], 2);
    assert_eq!(first["data"]["stats"]["kept"], 2);
    let state_path = home.path().join(".cache/abx/state.json");
    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(state["cookies"].as_array().unwrap().len(), 2);
    assert_eq!(state["origins"], serde_json::json!([]));
    // __Host- 前缀与 session cookie 原样保留
    let host_cookie =
        state["cookies"].as_array().unwrap().iter().find(|c| c["name"] == "__Host-x").unwrap();
    assert_eq!(host_cookie["domain"], "example.com");
    assert_eq!(host_cookie["session"], true);
    assert_eq!(host_cookie["expires"], -1);
    assert_eq!(host_cookie["sameSite"], "None");

    let second_out = abx(home.path()).args(["sync", "--json"]).output().unwrap();
    assert!(second_out.status.success());
    let second: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&second_out.stdout).trim()).unwrap();
    assert_eq!(second["ok"], true);
    assert_eq!(second["data"]["rebuilt"], false);
    assert!(second["data"]["stats"].is_null());

    // --force 无条件重建
    let forced_out = abx(home.path()).args(["sync", "--json", "--force"]).output().unwrap();
    assert!(forced_out.status.success());
    let forced: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&forced_out.stdout).trim()).unwrap();
    assert_eq!(forced["data"]["rebuilt"], true);
}

#[test]
fn sync_human_output_mentions_state_path() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).arg("sync").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("sidecar 不存在"), "{stdout}");

    create_sidecar(
        &home.path().join(".agentcookie/cookies-plain.db"),
        &[(".example.com", "sid", "abc", 1)],
    );
    let out = abx(home.path()).arg("sync").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("已重建 state"), "{stdout}");
    assert!(stdout.contains("state.json"), "{stdout}");
}

#[test]
fn sync_json_reports_invalid_config_as_error_envelope() {
    let home = tempfile::tempdir().unwrap();
    let cfg_dir = home.path().join(".config/abx");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.toml"), "domain_allowlist = [\n").unwrap();
    let out = abx(home.path()).args(["sync", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let json: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(json["ok"], false);
    let error = json["error"].as_str().unwrap();
    assert!(error.contains("config.toml"), "{error}");
}

#[expect(clippy::unwrap_used, reason = "测试辅助函数：分配端口失败即 panic")]
fn free_port() -> u16 {
    // 用内核分配临时端口，保证 nextest 的多测试进程之间也不会拿到同一个端口；
    // 进程内再去重，避免先后两次拿到同一个刚释放的端口（hub/node 抢同一端口）。
    static ALLOCATED: Mutex<Option<HashSet<u16>>> = Mutex::new(None);
    loop {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut guard = ALLOCATED.lock().unwrap();
        if guard.get_or_insert_with(HashSet::new).insert(port) {
            return port;
        }
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// 启动一个临时本地 hub（隔离 HOME），用于 `abx node hub add` 的发现握手与多 hub 集成测试。
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备数据失败即 panic")]
fn spawn_test_hub(id: &str, root_key: &str) -> (tempfile::TempDir, ChildGuard, String, String) {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let addr = format!("127.0.0.1:{port}");
    let cfg_dir = home.path().join(".config/abx");
    fs::create_dir_all(&cfg_dir).unwrap();
    let cfg = format!(
        "[node]\nrole = \"hub\"\nid = \"{id}\"\ndescription = \"测试 hub：Chrome 与 cookie sink\"\nlisten = \"{addr}\"\nnetwork_token = \"hub-secret\"\nnode_key = \"{root_key}\"\ncookie_sync = \"off\"\n"
    );
    fs::write(cfg_dir.join("config.toml"), cfg).unwrap();
    let child =
        abx(home.path()).args(["hub"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let guard = ChildGuard(child);
    wait_port_open(addr.parse().unwrap(), Duration::from_secs(3), "测试 hub 监听");
    let uid = abx_core::config::node_uid_from_key(root_key);
    (home, guard, addr, uid)
}

#[test]
fn inject_requires_exactly_one_target() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).arg("inject").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("必须且只能指定"), "{stderr}");

    let conflict = abx(home.path())
        .args(["inject", "--session", "a", "--cdp", "ws://127.0.0.1:1/x"])
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(2));
}

#[test]
fn inject_cdp_without_state_reports_json_error() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path())
        .args(["inject", "--cdp", "ws://127.0.0.1:1/x", "--no-sync", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let json: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(json["ok"], false);
    assert!(json["error"].as_str().unwrap().contains("state 不存在"));
}

#[cfg(unix)]
#[test]
fn inject_all_managed_honours_registry_and_agent_browser_script() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let sidecar = home.path().join(".agentcookie/cookies-plain.db");
    create_sidecar(&sidecar, &[(".example.com", "sid", "abc", 1)]);
    let sync_out = abx(home.path()).args(["sync", "--json"]).output().unwrap();
    assert!(sync_out.status.success());

    let cache_dir = home.path().join(".cache/abx");
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(
        cache_dir.join("sessions.json"),
        r#"{"version":1,"sessions":{
            "s1":{"cookieSync":true,"kind":"managed","updatedAt":1},
            "off":{"cookieSync":false,"kind":"managed","updatedAt":1},
            "ext":{"cookieSync":false,"kind":"external","updatedAt":1}
        }}"#,
    )
    .unwrap();

    let fake = home.path().join("fake-agent-browser");
    fs::write(
        &fake,
        r#"#!/bin/sh
if [ "$1" = "session" ] && [ "$2" = "list" ]; then
  echo '{"success":true,"data":{"sessions":["s1","off","ext"]}}'
  exit 0
fi
if [ "$1" = "--session" ] && [ "$2" = "s1" ]; then
  echo '{"success":true,"data":{"cdpUrl":"ws://127.0.0.1:1/devtools/browser/x"}}'
  exit 0
fi
echo '{"success":false,"error":"unexpected args"}'
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

    let out = abx(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .args(["inject", "--all-managed", "--no-sync", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let json: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(json["ok"], false);
    let skipped = json["data"]["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 2);
    assert!(skipped.iter().any(|e| e["session"] == "off" && e["reason"] == "disabled"));
    assert!(skipped.iter().any(|e| e["session"] == "ext" && e["reason"] == "external"));
    let errors = json["data"]["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["target"], "session:s1");
    assert_eq!(json["data"]["injected"].as_array().unwrap().len(), 0);
}

#[cfg(unix)]
#[test]
fn inject_all_managed_default_scans_all_sources_and_matches_each_session() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "one", 1)]);
    create_source_sidecar(home.path(), "mac-2", &[(".example.com", "sid", "two", 1)]);
    create_source_sidecar(home.path(), "mac-3", &[]);
    mark_default_source(home.path(), "mac-1");
    // mac-3 的 sidecar 损坏，state 不可用；不应影响其他 source 的规划。
    fs::write(home.path().join(".agentcookie/sources/mac-3/cookies-plain.db"), b"broken").unwrap();
    for args in [
        vec!["sync", "--json"],
        vec!["sync", "--source", "mac-1", "--json"],
        vec!["sync", "--source", "mac-2", "--json"],
    ] {
        let out = abx(home.path()).args(&args).output().unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    }
    let cache_dir = home.path().join(".cache/abx");
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(
        cache_dir.join("sessions.json"),
        r#"{"version":1,"sessions":{
            "legacy":{"cookieSync":true,"kind":"managed","updatedAt":1},
            "s1":{"cookieSync":true,"kind":"managed","cookieSource":"mac-1","updatedAt":1},
            "s2":{"cookieSync":true,"kind":"managed","cookieSource":"mac-2","updatedAt":1},
            "missing":{"cookieSync":true,"kind":"managed","cookieSource":"mac-3","updatedAt":1},
            "off":{"cookieSync":false,"kind":"managed","updatedAt":1}
        }}"#,
    )
    .unwrap();

    let fake = home.path().join("fake-agent-browser");
    fs::write(
        &fake,
        r#"#!/bin/sh
if [ "$1" = "session" ] && [ "$2" = "list" ]; then
  echo '{"success":true,"data":{"sessions":["legacy","s1","s2","missing","off"]}}'
  exit 0
fi
echo '{"success":false,"error":"dry-run should not call cdp-url"}'
exit 1
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

    // 省略 --source：扫描所有 source，按注册表 cookieSource 精确匹配；缺失 source 只跳过自身。
    let out = abx(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .args(["inject", "--all-managed", "--no-sync", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "mac-3 加载失败应记入 errors 并返回非 0");
    let json: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    let mut would = json["data"]["wouldInject"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    would.sort();
    assert_eq!(would, vec!["legacy".to_string(), "s1".to_string(), "s2".to_string()]);
    let skipped = json["data"]["skipped"].as_array().unwrap();
    assert!(
        skipped.iter().any(|e| e["session"] == "missing" && e["reason"] == "source-unavailable"),
        "{skipped:?}"
    );
    assert!(skipped.iter().any(|e| e["session"] == "off" && e["reason"] == "disabled"));
    assert!(
        json["data"]["errors"].as_array().unwrap().iter().any(|e| e["target"] == "state:mac-3")
    );

    // 显式 --source mac-2：只规划归属 mac-2 的 session，不再加载其他 source。
    let out = abx(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .args(["inject", "--all-managed", "--source", "mac-2", "--no-sync", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let json: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(json["data"]["wouldInject"], serde_json::json!(["s2"]));
    let skipped = json["data"]["skipped"].as_array().unwrap();
    assert!(
        skipped.iter().any(|e| e["session"] == "legacy" && e["reason"] == "other-source")
            && skipped.iter().any(|e| e["session"] == "s1" && e["reason"] == "other-source"),
        "{skipped:?}"
    );
}

#[cfg(unix)]
fn abw(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_abw"));
    cmd.env("HOME", home);
    for key in [
        "ABX_CONFIG",
        "ABX_STATE_PATH",
        "ABX_SIDECAR_DB",
        "ABX_CACHE_DIR",
        "ABX_DATA_DIR",
        "ABX_AGENT_BROWSER",
        "ABX_AGENTCOOKIE",
        "ABX_AGENTCOOKIE_MIRROR",
        "ABX_AGENTCOOKIE_ASSET",
        "ABX_REMOTE_PORT",
        "ABX_WATCH_INTERVAL_MS",
        "ABX_NODE_ID",
        "ABX_NODE_LISTEN",
        "ABX_NODE_ADVERTISE",
        "AGENT_BROWSER_SESSION",
        "AGENT_BROWSER_STATE",
        "ABX_NO_COOKIE_SYNC",
        "ABX_COOKIE_SOURCE",
        "ABX_SESSION_SCOPE",
        "ABX_FORWARD_IDLE_SECS",
        "FAKE_ARGV",
        "FAKE_EXIT",
        "FAKE_SLEEP",
        "FAKE_SESSION_ARGV",
        "FAKE_SESSION_EXIT",
        "FAKE_SESSION_OUTPUT",
        "FAKE_SESSION_EMPTY",
        "FAKE_AGENTCOOKIE_JSON",
        "FAKE_AGENTCOOKIE_FAIL",
        "FAKE_AGENTCOOKIE_INVALID",
        "FAKE_AGENTCOOKIE_LOG",
        "FAKE_AGENTCOOKIE_ARGV",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

/// 只断言参数/配置校验的用例用这个：把 agent-browser 指向假可执行文件，避免在未安装
/// agent-browser 的环境（CI runner）里在解析阶段就退出 127，掩盖真正的校验结果。
#[cfg(unix)]
fn abw_with_fake_browser(home: &Path) -> Command {
    let fake = home.join("fake-agent-browser");
    if !fake.exists() {
        write_fake_browser(&fake);
    }
    let mut cmd = abw(home);
    cmd.env("ABX_AGENT_BROWSER", &fake);
    cmd
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备配置文件失败即 panic")]
fn write_node_config(home: &Path, cookie_sync: &str) {
    let cfg_dir = home.join(".config/abx");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.toml"), format!("[node]\ncookie_sync = \"{cookie_sync}\"\n"))
        .unwrap();
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备/读取数据失败即 panic")]
fn write_fake_browser(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    fs::write(
        path,
        "#!/bin/sh\n\
if [ \"$1\" = \"session\" ] && [ \"$2\" = \"list\" ]; then\n\
  if [ -n \"$FAKE_LIST_FAIL\" ]; then printf 'boom\\n' >&2; exit 1; fi\n\
  if [ -n \"$FAKE_LIST_ACTIVE\" ]; then\n\
    printf '{\"success\":true,\"data\":{\"sessions\":[\"%s\"]}}\\n' \"$FAKE_LIST_ACTIVE\"\n\
  else\n\
    printf '{\"success\":true,\"data\":{\"sessions\":[]}}\\n'\n\
  fi\n\
  exit 0\n\
fi\n\
if [ -n \"$FAKE_ARGV\" ]; then printf '%s\\n' \"$@\" > \"$FAKE_ARGV\"; fi\n\
if [ -n \"$FAKE_SLEEP\" ]; then sleep \"$FAKE_SLEEP\"; fi\n\
exit \"${FAKE_EXIT:-0}\"\n",
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备/读取数据失败即 panic")]
fn write_scope_fake_browser(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    fs::write(
        path,
        "#!/bin/sh\n\
if [ \"$1\" = \"session\" ] && [ \"$2\" = \"id\" ] && [ \"$3\" = \"--scope\" ] && [ \"$5\" = \"--prefix\" ]; then\n\
  if [ -n \"$FAKE_SESSION_ARGV\" ]; then printf '%s\\n' \"$@\" > \"$FAKE_SESSION_ARGV\"; fi\n\
  if [ -n \"$FAKE_SESSION_EXIT\" ]; then exit \"$FAKE_SESSION_EXIT\"; fi\n\
  if [ -n \"$FAKE_SESSION_EMPTY\" ]; then exit 0; fi\n\
  if [ -n \"$FAKE_SESSION_OUTPUT\" ]; then printf '%s\\n' \"$FAKE_SESSION_OUTPUT\"; exit 0; fi\n\
  case \"$4\" in\n\
    cwd) printf 'abw-cwd-deadbeef1234\\n';;\n\
    git-root) printf 'abw-git-root-deadbeef1234\\n';;\n\
    *) printf 'abw-worktree-deadbeef1234\\n';;\n\
  esac\n\
  exit 0\n\
fi\n\
if [ -n \"$FAKE_ARGV\" ]; then printf '%s\\n' \"$@\" > \"$FAKE_ARGV\"; fi\n\
if [ -n \"$FAKE_SLEEP\" ]; then sleep \"$FAKE_SLEEP\"; fi\n\
exit \"${FAKE_EXIT:-0}\"\n",
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备/读取数据失败即 panic")]
fn write_recording_fake_browser(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    fs::write(
        path,
        "#!/bin/sh\n\
if [ \"$1\" = \"session\" ] && [ \"$2\" = \"list\" ]; then\n\
  if [ -n \"$FAKE_LIST_FAIL\" ]; then printf 'boom\\n' >&2; exit 1; fi\n\
  if [ -n \"$FAKE_ACTIVE_SESSION\" ]; then\n\
    printf '{\"success\":true,\"data\":{\"sessions\":[\"%s\"]}}\\n' \"$FAKE_ACTIVE_SESSION\"\n\
  else\n\
    printf '{\"success\":true,\"data\":{\"sessions\":[]}}\\n'\n\
  fi\n\
  exit 0\n\
fi\n\
if [ -n \"$FAKE_LOG\" ]; then\n\
  printf 'CALL\\n' >> \"$FAKE_LOG\"\n\
  for a in \"$@\"; do printf 'ARG=%s\\n' \"$a\" >> \"$FAKE_LOG\"; done\n\
fi\n\
case \" $* \" in\n\
  *\" state load \"*)\n\
    if [ -n \"$FAKE_STATE_LOAD_EXIT\" ]; then\n\
      printf 'state load failed\\n' >&2\n\
      exit \"$FAKE_STATE_LOAD_EXIT\"\n\
    fi\n\
    ;;\n\
esac\n\
if [ -n \"$FAKE_ARGV\" ]; then printf '%s\\n' \"$@\" > \"$FAKE_ARGV\"; fi\n\
printf 'fake-browser-output\\n'\n\
exit \"${FAKE_EXIT:-0}\"\n",
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备/读取数据失败即 panic")]
fn read_browser_calls(home: &Path) -> Vec<Vec<String>> {
    let path = home.join("browser.log");
    if !path.exists() {
        return Vec::new();
    }
    let text = fs::read_to_string(path).unwrap();
    let mut calls = Vec::new();
    let mut current = Vec::new();
    for line in text.lines() {
        if line == "CALL" {
            if !current.is_empty() {
                calls.push(std::mem::take(&mut current));
            }
        } else if let Some(arg) = line.strip_prefix("ARG=") {
            current.push(arg.to_string());
        }
    }
    if !current.is_empty() {
        calls.push(current);
    }
    calls
}

#[cfg(unix)]
fn create_source_sidecar(home: &Path, source_id: &str, rows: &[(&str, &str, &str, i64)]) {
    create_sidecar(
        &home.join(".agentcookie/sources").join(source_id).join("cookies-plain.db"),
        rows,
    );
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备/读取数据失败即 panic")]
fn mark_default_source(home: &Path, source_id: &str) {
    fs::write(home.join(".agentcookie/sources/default"), format!("{source_id}\n")).unwrap();
}

#[cfg(unix)]
fn read_argv(home: &Path) -> Vec<String> {
    let path = home.join("argv.txt");
    // 文件不存在表示「没有调用过用户命令」（例如 strict 失败提前退出）。
    match fs::read_to_string(path) {
        Ok(text) => text.lines().map(str::to_string).collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => panic!("读取 argv.txt 失败: {err}"),
    }
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备/读取数据失败即 panic")]
fn read_session_argv(home: &Path) -> Vec<String> {
    let path = home.join("session-argv.txt");
    fs::read_to_string(path).unwrap().lines().map(str::to_string).collect()
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备/读取数据失败即 panic")]
fn read_registry(home: &Path) -> serde_json::Value {
    let text = fs::read_to_string(home.join(".cache/abx/sessions.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[cfg(unix)]
#[test]
fn abw_state_node_injects_state_and_registers_managed() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "abc", 1)]);
    mark_default_source(home.path(), "mac-1");
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state", "node:mac-1", "--session", "s1", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let state_path = home.path().join(".cache/abx/states/mac-1.json");
    assert!(state_path.exists(), "显式节点 profile 应刷新 state");
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--state".to_string(),
            state_path.to_string_lossy().into_owned(),
            "--session".to_string(),
            "s1".to_string(),
            "open".to_string(),
            "https://example.com".to_string(),
        ]
    );
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["cookieSync"], true);
    assert_eq!(registry["sessions"]["s1"]["kind"], "managed");
    assert_eq!(registry["sessions"]["s1"]["cookieSource"], "mac-1");
    assert!(registry["sessions"]["s1"].get("profile").is_none());
}

#[cfg(unix)]
#[test]
fn abw_profile_node_creates_profile_bootstraps_and_registers() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "remote-cookie", 1)]);
    mark_default_source(home.path(), "mac-1");
    let log = home.path().join("browser.log");
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args([
            "--profile",
            "node:mac-1",
            "--session",
            "s1",
            "--headed",
            "open",
            "https://example.com",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "fake-browser-output\n",
        "profile bootstrap 的 stdout 必须静默，只保留实际命令输出"
    );

    let profile_dir = home.path().join(".local/share/abx/profiles/node/mac-1");
    let profile_meta = fs::metadata(&profile_dir).unwrap();
    assert!(profile_meta.is_dir());
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(profile_meta.permissions().mode() & 0o777, 0o700);
    }
    let canonical_profile = fs::canonicalize(&profile_dir).unwrap();
    let canonical_profile_text = canonical_profile.to_string_lossy().into_owned();
    let state_path = home.path().join(".cache/abx/states/mac-1.json");
    assert!(state_path.exists());
    let state_text = fs::read_to_string(&state_path).unwrap();
    assert!(state_text.contains("remote-cookie"), "{state_text}");
    assert!(!home.path().join(".cache/abx/state.json").exists());

    let calls = read_browser_calls(home.path());
    assert_eq!(calls.len(), 2, "应只有一次 bootstrap 和一次实际命令: {calls:?}");
    assert_eq!(
        calls[0],
        vec![
            "--profile".to_string(),
            canonical_profile_text.clone(),
            "--session".to_string(),
            "s1".to_string(),
            "--headed".to_string(),
            "state".to_string(),
            "load".to_string(),
            state_path.to_string_lossy().into_owned(),
        ],
        "bootstrap 应保留全局 launch flags 并加载最新 state"
    );
    assert_eq!(
        calls[1],
        vec![
            "--profile".to_string(),
            canonical_profile_text,
            "--session".to_string(),
            "s1".to_string(),
            "--headed".to_string(),
            "open".to_string(),
            "https://example.com".to_string(),
        ],
        "实际命令应传入托管 profile 绝对路径，而不是 --state"
    );
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["cookieSync"], true);
    assert_eq!(registry["sessions"]["s1"]["cookieSource"], "mac-1");
    assert_eq!(registry["sessions"]["s1"]["profile"], "node:mac-1");
    assert_eq!(registry["sessions"]["s1"]["kind"], "managed");
}

#[cfg(unix)]
#[test]
fn abw_profile_node_bootstrap_failure_warns_or_fails_strict() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "remote-cookie", 1)]);
    mark_default_source(home.path(), "mac-1");
    let log = home.path().join("browser.log");

    // 非 strict：bootstrap 失败告警后继续执行实际命令。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .env("FAKE_STATE_LOAD_EXIT", "7")
        .args(["--profile", "node:mac-1", "--session", "s1", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Cookie 初始化失败"), "{stderr}");
    assert!(stderr.contains("继续执行原命令"), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "fake-browser-output\n");
    let calls = read_browser_calls(home.path());
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].windows(2).any(|w| w == ["state", "load"]), "{calls:?}");
    assert!(calls[1].iter().any(|a| a == "open"), "{calls:?}");

    // strict：bootstrap 失败退出 1，不执行实际命令。
    let _ = fs::remove_file(&log);
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .env("FAKE_STATE_LOAD_EXIT", "7")
        .args([
            "--profile",
            "node:mac-1",
            "--strict-cookie-sync",
            "--session",
            "s2",
            "open",
            "https://example.com",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Cookie 初始化失败"), "{stderr}");
    let calls = read_browser_calls(home.path());
    assert_eq!(calls.len(), 1, "strict 失败后不应执行实际命令: {calls:?}");
    assert!(calls[0].windows(2).any(|w| w == ["state", "load"]), "{calls:?}");
    assert!(!calls[0].iter().any(|a| a == "open"), "{calls:?}");
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
#[test]
fn abw_profile_node_reuses_active_session_and_rejects_conflicts() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "one", 1)]);
    create_source_sidecar(home.path(), "mac-2", &[(".example.com", "sid", "two", 1)]);
    mark_default_source(home.path(), "mac-1");
    let log = home.path().join("browser.log");
    let profile_dir = home.path().join(".local/share/abx/profiles/node/mac-1");
    let canonical_profile = fs::canonicalize({
        // 先创建目录再 canonicalize，避免平台路径差异。
        fs::create_dir_all(&profile_dir).unwrap();
        &profile_dir
    })
    .unwrap()
    .to_string_lossy()
    .into_owned();

    // 首次启动：bootstrap + 实际命令。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .args(["--profile", "node:mac-1", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(read_browser_calls(home.path()).len(), 2);
    fs::remove_file(&log).unwrap();

    // 同一 session 活跃且 profile 一致：不重复 bootstrap 或注入 state。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .env("FAKE_ACTIVE_SESSION", "s1")
        .args(["--profile", "node:mac-1", "--session", "s1", "snapshot"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let calls = read_browser_calls(home.path());
    assert_eq!(calls.len(), 1, "活跃 session 不应重复 bootstrap: {calls:?}");
    assert_eq!(
        calls[0],
        vec![
            "--profile".to_string(),
            canonical_profile.clone(),
            "--session".to_string(),
            "s1".to_string(),
            "snapshot".to_string(),
        ]
    );
    fs::remove_file(&log).unwrap();

    // 活跃 session 的普通后续命令不得清掉 profile 归属与 cookieSync 元数据。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .env("FAKE_ACTIVE_SESSION", "s1")
        .args(["--session", "s1", "snapshot"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["profile"], "node:mac-1");
    assert_eq!(registry["sessions"]["s1"]["cookieSource"], "mac-1");
    assert_eq!(registry["sessions"]["s1"]["cookieSync"], true);
    assert_eq!(read_browser_calls(home.path()).len(), 1);
    fs::remove_file(&log).unwrap();

    // 另一个 session 不得占用已被活跃 session 使用的 profile。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .env("FAKE_ACTIVE_SESSION", "s1")
        .args(["--profile", "node:mac-1", "--session", "s2", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("已被活跃 session `s1` 占用"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(read_browser_calls(home.path()).is_empty(), "冲突拒绝时不应启动浏览器");

    // 同一 session 不允许切换到另一个 profile。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .env("FAKE_ACTIVE_SESSION", "s1")
        .args(["--profile", "node:mac-2", "--session", "s1", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("不是以托管 profile"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(read_browser_calls(home.path()), Vec::<Vec<String>>::new());

    // 活跃 profile session 也不允许被 --state 命令接管。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .env("FAKE_ACTIVE_SESSION", "s1")
        .args(["--state", "node:mac-1", "--session", "s1", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("已在运行且使用托管 profile"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(read_browser_calls(home.path()), Vec::<Vec<String>>::new());
}

#[cfg(unix)]
#[test]
fn abw_profile_node_without_session_registers_default_session() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "one", 1)]);
    mark_default_source(home.path(), "mac-1");

    // 未显式 --session、未设置 AGENT_BROWSER_SESSION / --session-scope：实际挂到 agent-browser
    // 的 `default` session，必须与显式 session 一样写注册表，否则 watcher 无法增量注入。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .args(["--profile", "node:mac-1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["default"]["profile"], "node:mac-1");
    assert_eq!(registry["sessions"]["default"]["cookieSource"], "mac-1");
    assert_eq!(registry["sessions"]["default"]["cookieSync"], true);
    assert_eq!(registry["sessions"]["default"]["kind"], "managed");

    // 同一 profile 被活跃的 default session 占用时，另一个 session 必须被拒绝。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ACTIVE_SESSION", "default")
        .args(["--profile", "node:mac-1", "--session", "other", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("已被活跃 session `default` 占用"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn abw_profile_node_fails_closed_when_session_list_unavailable() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "one", 1)]);
    mark_default_source(home.path(), "mac-1");

    // 无法确认活跃 session 时，不允许对托管 profile 并发启动（Chrome 同一 user-data-dir
    // 并发会直接失败甚至损坏 profile），必须 fail-closed。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LIST_FAIL", "1")
        .args(["--profile", "node:mac-1", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("无法确认 session 活跃状态"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(read_browser_calls(home.path()), Vec::<Vec<String>>::new());

    // 非 profile 模式的旧降级行为保持不变：探测失败只影响是否重复注入 --state。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LIST_FAIL", "1")
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state", "node:mac-1", "--session", "s2", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
}

#[cfg(unix)]
#[test]
fn abw_profile_node_plain_and_disabled_commands_keep_ownership_metadata() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "one", 1)]);
    mark_default_source(home.path(), "mac-1");

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .args(["--profile", "node:mac-1", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    // 显式 --no-cookie-sync：归属元数据保留（仍是同一个托管 profile），
    // 但 cookieSync 必须置 false，否则 watcher 会继续向用户明确关闭同步的 session 注入。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ACTIVE_SESSION", "s1")
        .args(["--session", "s1", "--no-cookie-sync", "snapshot"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["profile"], "node:mac-1");
    assert_eq!(registry["sessions"]["s1"]["cookieSource"], "mac-1");
    assert_eq!(registry["sessions"]["s1"]["cookieSync"], false);
    assert_eq!(registry["sessions"]["s1"]["kind"], "managed");
}

#[cfg(unix)]
#[test]
fn abw_profile_node_equals_form_registers_managed_profile() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "one", 1)]);
    mark_default_source(home.path(), "mac-1");

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--profile=node:mac-1", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let profile_dir = home.path().join(".local/share/abx/profiles/node/mac-1");
    let canonical = fs::canonicalize(&profile_dir).unwrap().to_string_lossy().into_owned();
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--profile".to_string(),
            canonical,
            "--session".to_string(),
            "s1".to_string(),
            "open".to_string(),
            "https://x".to_string(),
        ]
    );
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["profile"], "node:mac-1");
    assert_eq!(registry["sessions"]["s1"]["cookieSource"], "mac-1");
}

#[cfg(unix)]
#[test]
fn abw_info_commands_with_node_selector_stay_pure() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);

    // 信息命令不校验 source 可用性、不刷新/创建 state、不建托管 profile 目录、不写注册表。
    for args in [
        vec!["--profile", "node:missing", "skills", "get", "core"],
        vec!["--state", "node:missing", "session", "id"],
        vec!["--profile", "node:mac-1", "--help"],
    ] {
        let out = abw(home.path()).env("ABX_AGENT_BROWSER", &fake).args(&args).output().unwrap();
        assert!(out.status.success(), "{args:?} stderr: {}", String::from_utf8_lossy(&out.stderr));
    }
    assert!(!home.path().join(".local/share/abx/profiles").exists());
    assert!(!home.path().join(".cache/abx/sessions.json").exists());
    assert!(!home.path().join(".cache/abx/states").exists());
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
#[test]
fn abw_session_scope_injects_derived_session_and_registers() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_scope_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "abc", 1)]);
    mark_default_source(home.path(), "mac-1");
    let session_args = home.path().join("session-argv.txt");
    let state_path = home.path().join(".cache/abx/states/mac-1.json");
    let state_path_text = state_path.to_string_lossy().into_owned();

    // CLI --session-scope worktree：精确调用 agent-browser session id 并注入结果
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .args([
            "--state",
            "node:mac-1",
            "--session-scope",
            "worktree",
            "open",
            "https://example.com",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_session_argv(home.path()),
        vec!["session", "id", "--scope", "worktree", "--prefix", "abw-worktree"]
    );
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--state".to_string(),
            state_path_text.clone(),
            "--session".to_string(),
            "abw-worktree-deadbeef1234".to_string(),
            "open".to_string(),
            "https://example.com".to_string(),
        ]
    );
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["abw-worktree-deadbeef1234"]["cookieSync"], true);
    assert_eq!(registry["sessions"]["abw-worktree-deadbeef1234"]["kind"], "managed");
    assert!(
        registry["sessions"]["abw-worktree-deadbeef1234"].get("sessionScopeFallback").is_none()
    );

    // 环境变量 ABX_SESSION_SCOPE=cwd
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .env("ABX_SESSION_SCOPE", "cwd")
        .args(["--state", "node:mac-1", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_session_argv(home.path()),
        vec!["session", "id", "--scope", "cwd", "--prefix", "abw-cwd"]
    );
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--state".to_string(),
            state_path_text.clone(),
            "--session".to_string(),
            "abw-cwd-deadbeef1234".to_string(),
            "open".to_string(),
            "https://example.com".to_string(),
        ]
    );

    // --session-scope=<scope> 等号写法与 git-root 作用域
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .args(["--state", "node:mac-1", "--session-scope=git-root", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_session_argv(home.path()),
        vec!["session", "id", "--scope", "git-root", "--prefix", "abw-git-root"]
    );
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--state".to_string(),
            state_path_text.clone(),
            "--session".to_string(),
            "abw-git-root-deadbeef1234".to_string(),
            "open".to_string(),
            "https://example.com".to_string(),
        ]
    );

    // 显式 --session 优先于自动 session：不调用 session id
    let _ = fs::remove_file(&session_args);
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .env("ABX_SESSION_SCOPE", "worktree")
        .args(["--state", "node:mac-1", "--session", "explicit", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!session_args.exists(), "显式 --session 不应调用 session id");
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--state".to_string(),
            state_path_text.clone(),
            "--session".to_string(),
            "explicit".to_string(),
            "open".to_string(),
            "https://example.com".to_string(),
        ]
    );
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["explicit"]["cookieSync"], true);
    assert_eq!(registry["sessions"]["explicit"]["kind"], "managed");

    // AGENT_BROWSER_SESSION 优先于自动 session：不调用 session id，也不重复注入 --session
    let _ = fs::remove_file(&session_args);
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .env("ABX_SESSION_SCOPE", "worktree")
        .env("AGENT_BROWSER_SESSION", "env-session")
        .args(["--state", "node:mac-1", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!session_args.exists(), "AGENT_BROWSER_SESSION 优先时不应调用 session id");
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--state".to_string(),
            state_path_text.clone(),
            "open".to_string(),
            "https://example.com".to_string(),
        ]
    );
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["env-session"]["cookieSync"], true);
    assert_eq!(registry["sessions"]["env-session"]["kind"], "managed");

    // CLI off 覆盖环境变量 ABX_SESSION_SCOPE
    let _ = fs::remove_file(&session_args);
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .env("ABX_SESSION_SCOPE", "worktree")
        .args(["--state", "node:mac-1", "--session-scope", "off", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!session_args.exists(), "off 应覆盖环境变量并且不调用 session id");
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--state".to_string(),
            state_path_text.clone(),
            "open".to_string(),
            "https://example.com".to_string(),
        ]
    );

    // 未开启时保持原行为：不自动生成 session
    let _ = fs::remove_file(&session_args);
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .args(["--state", "node:mac-1", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!session_args.exists());
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--state".to_string(),
            state_path_text,
            "open".to_string(),
            "https://example.com".to_string(),
        ]
    );
}

#[cfg(unix)]
#[test]
fn abw_session_scope_info_commands_ignore_env_and_skip_derivation() {
    let home = tempfile::tempdir().unwrap();
    let fake = home.path().join("fake-agent-browser");
    write_scope_fake_browser(&fake);
    let session_args = home.path().join("session-argv.txt");

    // 非法 ABX_SESSION_SCOPE 不应拦截信息命令
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .env("ABX_SESSION_SCOPE", "bogus")
        .args(["skills", "get", "core"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!session_args.exists(), "信息命令不应触发 session 推导");
    assert_eq!(read_argv(home.path()), vec!["skills", "get", "core"]);

    // 合法 ABX_SESSION_SCOPE 下，session id 信息命令原样透传且不注入 --session
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .env("ABX_SESSION_SCOPE", "worktree")
        .args(["--session-scope", "worktree", "session", "id", "--scope", "worktree"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(!session_args.exists(), "session id 信息命令不应递归触发 session 推导");
    assert_eq!(read_argv(home.path()), vec!["session", "id", "--scope", "worktree"]);
}

#[cfg(unix)]
#[test]
fn abw_session_scope_invalid_or_missing_env_exits_2() {
    let home = tempfile::tempdir().unwrap();
    let fake = home.path().join("fake-agent-browser");
    write_scope_fake_browser(&fake);

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_SESSION_SCOPE", "bogus")
        .args(["open", "https://example.com"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("无效的 ABX_SESSION_SCOPE 取值 `bogus`"), "stderr: {stderr}");

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .args(["--session-scope", "--cdp", "9222", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--session-scope 缺少取值"), "stderr: {stderr}");
}

#[cfg(unix)]
#[test]
fn abw_session_scope_accepts_dotted_and_mixed_case_session_id() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_scope_fake_browser(&fake);
    create_sidecar(
        &home.path().join(".agentcookie/cookies-plain.db"),
        &[(".example.com", "sid", "abc", 1)],
    );
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_OUTPUT", "Abw.Worktree-01")
        .args(["--session-scope", "worktree", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let argv = read_argv(home.path());
    assert!(argv.windows(2).any(|w| w == ["--session", "Abw.Worktree-01"]), "{argv:?}");
    // 普通命令（无 Cookie 选择器）不写注册表：没有归属可记，也没有 profile/state 需要
    // watcher 续注。
    assert!(!home.path().join(".cache/abx/sessions.json").exists(), "普通命令不应写注册表");
}

#[cfg(unix)]
#[test]
fn abw_session_scope_derivation_failure_falls_back_to_default_session() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_scope_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "abc", 1)]);
    mark_default_source(home.path(), "mac-1");
    let session_args = home.path().join("session-argv.txt");
    let state_path = home.path().join(".cache/abx/states/mac-1.json");
    let state_path_text = state_path.to_string_lossy().into_owned();

    // git-root 在非 git 目录由 agent-browser 报错：告警明确回退默认 session
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .env("FAKE_SESSION_EXIT", "1")
        .args([
            "--state",
            "node:mac-1",
            "--session-scope",
            "git-root",
            "open",
            "https://example.com",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("无法生成 git-root session id"), "stderr: {stderr}");
    assert!(stderr.contains("回退到默认 session"), "stderr: {stderr}");
    assert!(stderr.contains("未做隔离"), "stderr: {stderr}");
    let registry = read_registry(home.path());
    assert_eq!(
        registry["sessionScopeFallback"]["scope"], "git-root",
        "回退到默认 session 时注册表应记录 sessionScopeFallback: {registry}"
    );
    assert_eq!(
        read_session_argv(home.path()),
        vec!["session", "id", "--scope", "git-root", "--prefix", "abw-git-root"]
    );
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--state".to_string(),
            state_path_text.clone(),
            "open".to_string(),
            "https://example.com".to_string(),
        ]
    );

    // 空输出与非法 id 同样告警并回退默认 session
    for (key, value, needle) in [
        ("FAKE_SESSION_EMPTY", "1", "session id 非法"),
        ("FAKE_SESSION_OUTPUT", "bad id!", "session id 非法"),
    ] {
        let out = abw(home.path())
            .env("ABX_AGENT_BROWSER", &fake)
            .env("FAKE_ARGV", home.path().join("argv.txt"))
            .env("FAKE_SESSION_ARGV", &session_args)
            .env(key, value)
            .args([
                "--state",
                "node:mac-1",
                "--session-scope",
                "worktree",
                "open",
                "https://example.com",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(needle), "stderr: {stderr}");
        assert!(stderr.contains("回退到默认 session"), "stderr: {stderr}");
        assert_eq!(
            read_argv(home.path()),
            vec![
                "--state".to_string(),
                state_path_text.clone(),
                "open".to_string(),
                "https://example.com".to_string(),
            ]
        );
    }
}

#[cfg(unix)]
#[test]
fn abw_session_scope_applies_to_external_and_disabled_modes() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_scope_fake_browser(&fake);
    create_sidecar(
        &home.path().join(".agentcookie/cookies-plain.db"),
        &[(".example.com", "sid", "abc", 1)],
    );
    let session_args = home.path().join("session-argv.txt");
    let state_path = home.path().join(".cache/abx/state.json");

    // --remote（external）：仍按作用域生成 session，但不刷新/注入 state
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .args(["--cdp", "9222", "--session-scope", "worktree", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_session_argv(home.path()),
        vec!["session", "id", "--scope", "worktree", "--prefix", "abw-worktree"]
    );
    assert_eq!(
        read_argv(home.path()),
        vec!["--session", "abw-worktree-deadbeef1234", "--cdp", "9222", "open", "https://x",]
    );
    assert!(!state_path.exists(), "external 模式不应刷新 or 注入 state");
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["abw-worktree-deadbeef1234"]["kind"], "external");
    assert_eq!(registry["sessions"]["abw-worktree-deadbeef1234"]["cookieSync"], false);

    // 显式 --cdp（external）：同样套用 session-scope
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .args(["--cdp", "9222", "--session-scope", "worktree", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_argv(home.path()),
        vec!["--session", "abw-worktree-deadbeef1234", "--cdp", "9222", "open", "https://x",]
    );

    // --no-cookie-sync（disabled）：保留 session 隔离，但不注入 state 且注册为 disabled
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .args(["--no-cookie-sync", "--session-scope", "worktree", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_argv(home.path()),
        vec!["--session", "abw-worktree-deadbeef1234", "open", "https://example.com",]
    );
    assert!(!state_path.exists());
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["abw-worktree-deadbeef1234"]["kind"], "managed");
    assert_eq!(registry["sessions"]["abw-worktree-deadbeef1234"]["cookieSync"], false);

    // 显式 --state（disabled）：session-scope 仍注入到 --state 之后
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_SESSION_ARGV", &session_args)
        .args([
            "--state",
            "/mine.json",
            "--session-scope",
            "worktree",
            "open",
            "https://example.com",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--state",
            "/mine.json",
            "--session",
            "abw-worktree-deadbeef1234",
            "open",
            "https://example.com",
        ]
    );
}

#[cfg(unix)]
#[test]
fn abw_no_cookie_sync_skips_state_and_marks_disabled() {
    let home = tempfile::tempdir().unwrap();
    let fake = home.path().join("fake-agent-browser");
    write_fake_browser(&fake);
    create_sidecar(
        &home.path().join(".agentcookie/cookies-plain.db"),
        &[(".example.com", "sid", "abc", 1)],
    );
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--no-cookie-sync", "--session", "s2", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(read_argv(home.path()), vec!["--session", "s2", "open", "https://example.com"]);
    assert!(!home.path().join(".cache/abx/state.json").exists());
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s2"]["cookieSync"], false);
    assert_eq!(registry["sessions"]["s2"]["kind"], "managed");
}

#[cfg(unix)]
#[test]
fn abw_explicit_state_is_not_overridden() {
    let home = tempfile::tempdir().unwrap();
    let fake = home.path().join("fake-agent-browser");
    write_fake_browser(&fake);
    create_sidecar(
        &home.path().join(".agentcookie/cookies-plain.db"),
        &[(".example.com", "sid", "abc", 1)],
    );
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--session", "s3", "--state", "/mine.json", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        read_argv(home.path()),
        vec!["--session", "s3", "--state", "/mine.json", "open", "https://x"]
    );
    assert!(!home.path().join(".cache/abx/state.json").exists());
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s3"]["cookieSync"], false);
    assert_eq!(registry["sessions"]["s3"]["kind"], "managed");
}

#[cfg(unix)]
#[test]
fn abw_cdp_is_external_without_state_and_remote_removed() {
    let home = tempfile::tempdir().unwrap();
    let fake = home.path().join("fake-agent-browser");
    write_fake_browser(&fake);
    create_sidecar(
        &home.path().join(".agentcookie/cookies-plain.db"),
        &[(".example.com", "sid", "abc", 1)],
    );

    // 原生 --cdp：原样透传，不注入 --pin-tab，记 external。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--cdp", "9222", "--session", "s4", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_argv(home.path()),
        vec!["--cdp", "9222", "--session", "s4", "open", "https://x"]
    );
    assert!(!home.path().join(".cache/abx/state.json").exists());
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s4"]["cookieSync"], false);
    assert_eq!(registry["sessions"]["s4"]["kind"], "external");

    // 用户显式 --pin-tab：原样保留一次，wrapper 不重复注入。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--cdp", "9222", "--pin-tab", "--session", "s4b", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_argv(home.path()),
        vec!["--cdp", "9222", "--pin-tab", "--session", "s4b", "open", "https://x"]
    );

    // WebSocket URL 也原样透传。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args([
            "--cdp",
            "ws://127.0.0.1:9333/devtools/browser/local-uuid",
            "--session",
            "s6",
            "open",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_argv(home.path()),
        vec!["--cdp", "ws://127.0.0.1:9333/devtools/browser/local-uuid", "--session", "s6", "open",]
    );
    assert_eq!(read_registry(home.path())["sessions"]["s6"]["kind"], "external");

    // --remote / --node 已移除，给出迁移提示。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .args(["--remote", "9222", "--session", "s5", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("`--remote` 已移除") && stderr.contains("--cdp"), "{stderr}");

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .args(["--node", "mac-1", "open", "https://x"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("`--node` 已移除") && stderr.contains("--cdp node://"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn abw_passthrough_exit_code_and_registry_env_session() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_fake_browser(&fake);
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_EXIT", "7")
        .env("AGENT_BROWSER_SESSION", "env-session")
        .args(["open", "https://x"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    // 透传命令不指定 Cookie 选择器，不产生注册表条目（也不会写成 disabled）。
    assert!(!home.path().join(".cache/abx/sessions.json").exists(), "普通命令不应写注册表");
}

#[cfg(unix)]
#[test]
fn abw_missing_agent_browser_exits_127_with_hint() {
    let home = tempfile::tempdir().unwrap();
    let empty_bin = home.path().join("empty-bin");
    fs::create_dir_all(&empty_bin).unwrap();
    let out =
        abw(home.path()).env("PATH", &empty_bin).args(["open", "https://x"]).output().unwrap();
    assert_eq!(out.status.code(), Some(127));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("npm i -g agent-browser"), "{stderr}");
    assert!(stderr.contains("ABX_AGENT_BROWSER"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn abw_skips_shim_pointing_to_itself_when_resolving_from_path() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let shim_dir = home.path().join("shim-bin");
    let real_dir = home.path().join("real-bin");
    fs::create_dir_all(&shim_dir).unwrap();
    fs::create_dir_all(&real_dir).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_abw"), shim_dir.join("agent-browser")).unwrap();
    let real = real_dir.join("agent-browser");
    write_fake_browser(&real);
    fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}:{}",
        shim_dir.display(),
        real_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = abw(home.path())
        .env("PATH", path)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    // 由真正的 fake 执行并记录 argv（而不是递归调用 abw 自身）
    assert_eq!(read_argv(home.path()).last().map(String::as_str), Some("https://x"));
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
#[test]
fn abw_state_node_selects_source_state_and_registry() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_fake_browser(&fake);
    let sources_dir = home.path().join(".agentcookie/sources");
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "default-cookie", 1)]);
    create_source_sidecar(home.path(), "mac-2", &[(".example.com", "sid", "second-cookie", 1)]);
    fs::write(sources_dir.join("default"), "mac-1\n").unwrap();

    // 省略 --profile node:<uid>：不再默认使用首个/默认 source，也不注入 state。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--session", "s0", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(read_argv(home.path()), vec!["--session", "s0", "open", "https://x"]);
    assert!(!home.path().join(".cache/abx/state.json").exists(), "省略节点 profile 不应刷新 state");
    // 普通命令不写注册表：没有 Cookie 归属需要 watcher 续注。
    assert!(!home.path().join(".cache/abx/sessions.json").exists(), "普通命令不应写注册表");

    // 命名空间 --state node:<source-uid> 消费自身参数并注入对应 source 快照。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state", "node:mac-2", "--session", "s2", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let argv = read_argv(home.path());
    assert_eq!(
        argv.iter().filter(|arg| arg.as_str() == "--profile").count(),
        0,
        "节点 state 不应透传: {argv:?}"
    );
    let state_pos = argv.iter().position(|a| a == "--state").unwrap();
    let state_path = Path::new(&argv[state_pos + 1]);
    assert_eq!(state_path, home.path().join(".cache/abx/states/mac-2.json"));
    let state_text = fs::read_to_string(state_path).unwrap();
    assert!(state_text.contains("second-cookie"), "{state_text}");
    assert!(!state_text.contains("default-cookie"), "{state_text}");
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s2"]["cookieSync"], true);
    assert_eq!(registry["sessions"]["s2"]["cookieSource"], "mac-2");

    // 等号写法同样生效；显式选择默认 source 也必须使用稳定 uid 路径并记录 cookieSource。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state=node:mac-1", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let argv = read_argv(home.path());
    let state_pos = argv.iter().position(|a| a == "--state").unwrap();
    assert_eq!(Path::new(&argv[state_pos + 1]), home.path().join(".cache/abx/states/mac-1.json"));
    let state_text = fs::read_to_string(home.path().join(".cache/abx/states/mac-1.json")).unwrap();
    assert!(state_text.contains("default-cookie"), "{state_text}");
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["cookieSync"], true);
    assert_eq!(registry["sessions"]["s1"]["cookieSource"], "mac-1");

    // 原生 --profile 继续透传给 agent-browser，不触发远端 Cookie 注入。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--profile", "Default", "--session", "s-native", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_argv(home.path()),
        vec!["--profile", "Default", "--session", "s-native", "open", "https://x"]
    );
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s-native"]["cookieSync"], false);
    assert!(registry["sessions"]["s-native"].get("cookieSource").is_none());

    // 不存在的显式节点 source 应失败，而不是悄悄用默认 source。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state", "node:missing", "--session", "sx", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("未知的 cookie source `missing`"), "{stderr}");
    assert!(stderr.contains("--state node:<source-uid>"), "{stderr}");
    assert!(stderr.contains("--profile node:<source-uid>"), "{stderr}");
    assert!(stderr.contains("可用 source: mac-1（默认）, mac-2"), "{stderr}");
    assert!(stderr.contains("默认 source: mac-1"), "{stderr}");

    // abw cookie-sources 展示可用 source 与默认 source（人读 + JSON）。
    let out = abw(home.path()).args(["cookie-sources"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("mac-1") && stdout.contains("mac-2"), "{stdout}");
    assert!(stdout.contains("默认 source: mac-1"), "{stdout}");
    let out = abw(home.path()).args(["cookie-sources", "--json"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["data"]["default"], "mac-1");
    let sources = json["data"]["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0]["id"], "mac-1");
    assert_eq!(sources[0]["default"], true);
    assert_eq!(sources[1]["id"], "mac-2");
    assert_eq!(sources[1]["default"], false);
    let out = abw(home.path()).args(["cookie-sources", "--all"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("仅支持 --json"));

    // abx sync --source 可直接重建指定 source 的 state。
    fs::remove_file(home.path().join(".cache/abx/states/mac-2.json")).unwrap();
    let out = abx(home.path()).args(["sync", "--source", "mac-2", "--json"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["data"]["rebuilt"], true);
    assert!(home.path().join(".cache/abx/states/mac-2.json").exists());

    // status 汇总默认 source 与所有 source。
    let out = abx(home.path()).args(["status", "--json"]).output().unwrap();
    assert!(out.status.success());
    let status: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["data"]["defaultCookieSource"], "mac-1");
    assert_eq!(status["data"]["cookieSources"].as_array().unwrap().len(), 2);
    assert_eq!(status["data"]["cookieSources"][0]["id"], "mac-1");
    assert_eq!(status["data"]["cookieSources"][0]["default"], true);
}

#[test]
fn hub_add_discovers_identity_and_rejects_duplicate_address() {
    let (_hub_home, _hub_guard, hub_addr, hub_uid) = spawn_test_hub("win11", &"c".repeat(64));
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).args(["node", "hub", "add", &hub_addr]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&hub_addr) && stdout.contains("win11") && stdout.contains(&hub_uid),
        "{stdout}"
    );

    let list = abx(home.path()).args(["node", "hub", "list", "--json"]).output().unwrap();
    assert!(list.status.success(), "stderr: {}", String::from_utf8_lossy(&list.stderr));
    let json: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(json["data"]["hubs"][0]["name"], "win11");
    assert_eq!(json["data"]["hubs"][0]["uid"], hub_uid);
    assert_eq!(json["data"]["hubs"][0]["address"], hub_addr);

    let dup = abx(home.path()).args(["node", "hub", "add", &hub_addr]).output().unwrap();
    assert_eq!(dup.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&dup.stderr).contains("已被 hub `win11`"));

    let offline = abx(home.path()).args(["node", "hub", "add", "127.0.0.1:1"]).output().unwrap();
    assert_eq!(offline.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&offline.stderr).contains("无法从"));
}

#[test]
fn hub_add_allows_same_display_name_for_different_hubs_and_requires_uid_to_disambiguate() {
    let (_hub_a_home, _hub_a_guard, hub_a_addr, hub_a_uid) =
        spawn_test_hub("win11", &"c".repeat(64));
    let (_hub_b_home, _hub_b_guard, hub_b_addr, hub_b_uid) =
        spawn_test_hub("win11", &"d".repeat(64));
    assert_ne!(hub_a_uid, hub_b_uid);
    let home = tempfile::tempdir().unwrap();
    for addr in [&hub_a_addr, &hub_b_addr] {
        let out = abx(home.path()).args(["node", "hub", "add", addr]).output().unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    }
    let list = abx(home.path()).args(["node", "hub", "list", "--json"]).output().unwrap();
    assert!(list.status.success());
    let json: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    let hubs = json["data"]["hubs"].as_array().unwrap();
    assert_eq!(hubs.len(), 2);
    assert_eq!(hubs[0]["name"], "win11");
    assert_eq!(hubs[1]["name"], "win11");
    assert_eq!(hubs[0]["uid"], hub_a_uid);
    assert_eq!(hubs[1]["uid"], hub_b_uid);

    let ambiguous = abx(home.path()).args(["node", "hub", "remove", "win11"]).output().unwrap();
    assert_eq!(ambiguous.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("匹配到多个 hub"));

    let removed = abx(home.path()).args(["node", "hub", "remove", &hub_a_uid]).output().unwrap();
    assert!(removed.status.success(), "stderr: {}", String::from_utf8_lossy(&removed.stderr));
    let list = abx(home.path()).args(["node", "hub", "list", "--json"]).output().unwrap();
    let json: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(json["data"]["hubs"].as_array().unwrap().len(), 1);
    assert_eq!(json["data"]["hubs"][0]["uid"], hub_b_uid);
}

#[test]
fn node_and_hub_rename_change_display_name_without_touching_uid_or_key() {
    let home = tempfile::tempdir().unwrap();
    let cfg_dir = home.path().join(".config/abx");
    fs::create_dir_all(&cfg_dir).unwrap();
    let key = "e".repeat(64);
    fs::write(
        cfg_dir.join("config.toml"),
        format!(
            "[node]\nrole = \"node\"\nid = \"mac-old\"\nuid = \"u-testnode1234567\"\nnode_key = \"{key}\"\nlisten = \"127.0.0.1:0\"\n"
        ),
    )
    .unwrap();
    let out = abx(home.path()).args(["node", "rename", "mac-new"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let parsed =
        abx_core::config::Config::parse(&fs::read_to_string(cfg_dir.join("config.toml")).unwrap())
            .unwrap();
    assert_eq!(parsed.node.id.as_deref(), Some("mac-new"));
    assert_eq!(parsed.node.uid.as_deref(), Some("u-testnode1234567"));
    assert_eq!(parsed.node.node_key.as_deref(), Some(key.as_str()));

    let reserved = abx(home.path()).args(["node", "rename", "hub"]).output().unwrap();
    assert_eq!(reserved.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&reserved.stderr).contains("保留名"));

    let hub_home = tempfile::tempdir().unwrap();
    let hub_cfg_dir = hub_home.path().join(".config/abx");
    fs::create_dir_all(&hub_cfg_dir).unwrap();
    let hub_cfg = hub_cfg_dir.join("config.toml");
    fs::write(
        &hub_cfg,
        format!(
            "[node]\nrole = \"hub\"\nid = \"hub-old\"\nuid = \"u-testhub12345678\"\nnode_key = \"{key}\"\nnetwork_token = \"tok\"\nlisten = \"127.0.0.1:0\"\n"
        ),
    )
    .unwrap();
    let out = abx(hub_home.path()).args(["hub", "rename", "hub-new"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let parsed = abx_core::config::Config::parse(&fs::read_to_string(&hub_cfg).unwrap()).unwrap();
    assert_eq!(parsed.node.id.as_deref(), Some("hub-new"));
    assert_eq!(parsed.node.uid.as_deref(), Some("u-testhub12345678"));
    assert_eq!(parsed.node.node_key.as_deref(), Some(key.as_str()));

    let registry = hub_home.path().join(".local/share/abx/hub-nodes.json");
    fs::create_dir_all(registry.parent().unwrap()).unwrap();
    fs::write(
        &registry,
        serde_json::json!({
            "version": 1,
            "nodes": [{
                "node_uid": "u-member-1",
                "node_id": "taken",
                "key_hash": "hash",
                "status": "approved",
                "listen_port": 7940,
                "last_addr": null,
                "created_at": 1,
                "updated_at": 1
            }]
        })
        .to_string(),
    )
    .unwrap();
    let collision = abx(hub_home.path()).args(["hub", "rename", "taken"]).output().unwrap();
    assert_eq!(collision.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&collision.stderr).contains("成员节点占用"));
}

#[test]
fn init_dry_run_plans_without_writing_files() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).args(["init", "--as", "node", "--dry-run"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[dry-run]"), "{stdout}");
    assert!(stdout.contains("尚未配置 hub"), "{stdout}");
    if cfg!(target_os = "macos") {
        assert!(stdout.contains("launchctl bootstrap"), "{stdout}");
    } else {
        assert!(stdout.contains("systemctl --user daemon-reload"), "{stdout}");
        assert!(stdout.contains("不再安装 agentcookie-sink 服务"), "{stdout}");
    }
    assert!(!home.path().join(".config/abx/config.toml").exists());
    assert!(!home.path().join(".config/agentcookie/sink.yaml").exists());
    assert!(!home.path().join(".config/systemd/user").exists());
}

#[test]
fn init_hub_dry_run_uses_defaults_without_required_flags() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).args(["init", "--as", "hub", "--dry-run"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("0.0.0.0:7940"), "{stdout}");
    assert!(stdout.contains("hub 将自动生成 32 字节随机网络 token"), "{stdout}");
    assert!(stdout.contains("abx node hub add"), "{stdout}");
    assert!(!home.path().join(".config/abx/config.toml").exists());
}

#[test]
#[allow(clippy::too_many_lines)]
fn init_sink_then_uninstall_roundtrip_with_local_agentcookie() {
    let home = tempfile::tempdir().unwrap();
    let (hub_home, _hub_guard, hub_addr, hub_uid) = spawn_test_hub("win11", &"c".repeat(64));
    let fake_agentcookie = home.path().join("agentcookie-bin");
    fs::write(&fake_agentcookie, "#!/bin/sh\nexit 0\n").unwrap();
    let out = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["init", "--as", "node", "--id", "mac-1", "--description", "Mac 工作机：Figma"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let config_text = fs::read_to_string(home.path().join(".config/abx/config.toml")).unwrap();
    assert!(config_text.contains("# managed by abx"));
    assert!(config_text.contains("description = \"Mac 工作机：Figma\""), "{config_text}");
    assert!(!config_text.contains("[[node.hubs]]"), "{config_text}");

    // 未配置 hub 时不允许添加无归属 peer。
    let orphan = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "peer", "add", "orphan", "n1"])
        .output()
        .unwrap();
    assert_eq!(orphan.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&orphan.stderr).contains("尚未配置 hub"));

    let add_hub = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "hub", "add", &hub_addr])
        .output()
        .unwrap();
    assert!(add_hub.status.success(), "stderr: {}", String::from_utf8_lossy(&add_hub.stderr));
    assert!(
        String::from_utf8_lossy(&add_hub.stdout)
            .contains("abx node peer set win11 --send-cookie on")
    );
    let list = abx(home.path()).args(["node", "hub", "list", "--json"]).output().unwrap();
    assert!(list.status.success());
    let json: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["data"]["hubs"][0]["name"], "win11");
    assert_eq!(json["data"]["hubs"][0]["uid"], hub_uid);
    assert_eq!(json["data"]["hubs"][0]["address"], hub_addr);
    assert_eq!(json["data"]["hubs"][0]["hasToken"], false);
    assert!(json["data"]["hubs"][0].get("cookieSync").is_none());

    // 同名或同地址重复添加 hub 均拒绝。
    let dup_addr = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "hub", "add", &hub_addr])
        .output()
        .unwrap();
    assert_eq!(dup_addr.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&dup_addr.stderr).contains("已被 hub `win11`"));

    // 入网和 cookie 出站授权是两步；默认 peer 已启用，但不发送 cookie。
    let peer_list = abx(home.path()).args(["node", "peer", "list", "--json"]).output().unwrap();
    assert!(peer_list.status.success(), "{}", String::from_utf8_lossy(&peer_list.stderr));
    let peer_json: serde_json::Value = serde_json::from_slice(&peer_list.stdout).unwrap();
    assert_eq!(peer_json["ok"], true);
    assert_eq!(peer_json["data"]["chromeAccess"], "all");
    assert_eq!(peer_json["data"]["peers"][0]["name"], "win11");
    assert_eq!(peer_json["data"]["peers"][0]["hub"], hub_uid);
    assert_eq!(peer_json["data"]["peers"][0]["nodeId"], "hub");
    assert_eq!(peer_json["data"]["peers"][0]["enabled"], true);
    assert_eq!(peer_json["data"]["peers"][0]["sendCookie"], false);
    assert_eq!(peer_json["data"]["peers"][0]["allowChrome"], false);

    // 模拟该机器此前已经完成过钥匙串授权（macOS 上 node 默认为 cookie source；
    // 首次 `--send-cookie on` 会在交互终端自动触发授权，非交互测试需先标记为 ok）。
    let source_state_dir = home.path().join(".cache/abx");
    fs::create_dir_all(&source_state_dir).unwrap();
    fs::write(
        source_state_dir.join("cookie-source-state.json"),
        "{\"status\":\"ok\",\"updatedAt\":1}\n",
    )
    .unwrap();

    let opt_in = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "peer", "set", "win11", "--send-cookie", "on"])
        .output()
        .unwrap();
    assert!(opt_in.status.success(), "{}", String::from_utf8_lossy(&opt_in.stderr));

    // 模拟 hub 已审批并已登记目标节点 n37（离线也可解析 uid）；客户端填入 hub 下发的 token。
    let hub_registry = hub_home.path().join(".local/share/abx/hub-nodes.json");
    fs::create_dir_all(hub_registry.parent().unwrap()).unwrap();
    fs::write(
        &hub_registry,
        serde_json::json!({
            "version": 1,
            "nodes": [{
                "node_uid": "u-n37-test",
                "node_id": "n37",
                "key_hash": "n37-key-hash",
                "status": "approved",
                "listen_port": 7940,
                "last_addr": null,
                "created_at": 1,
                "updated_at": 1
            }]
        })
        .to_string(),
    )
    .unwrap();
    abx::config::update_node_config(&home.path().join(".config/abx/config.toml"), |node| {
        node.hubs[0].network_token = "hub-secret".into();
        Ok(())
    })
    .unwrap();

    let add_peer = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args([
            "node",
            "peer",
            "add",
            "peer",
            "win11/n37",
            "--send-cookie",
            "on",
            "--allow-chrome",
            "on",
        ])
        .output()
        .unwrap();
    assert!(add_peer.status.success(), "stderr: {}", String::from_utf8_lossy(&add_peer.stderr));
    let list_after_add =
        abx(home.path()).args(["node", "peer", "list", "--json"]).output().unwrap();
    let peer_json: serde_json::Value = serde_json::from_slice(&list_after_add.stdout).unwrap();
    assert_eq!(peer_json["data"]["peers"].as_array().unwrap().len(), 2);
    assert_eq!(peer_json["data"]["peers"][1]["name"], "peer");
    assert_eq!(peer_json["data"]["peers"][1]["nodeId"], "n37");
    assert_eq!(peer_json["data"]["peers"][1]["sendCookie"], true);
    assert_eq!(peer_json["data"]["peers"][1]["allowChrome"], true);

    // 指向同一 (hub, node_id) 的 peer 不允许重复添加。
    let dup_peer = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "peer", "add", "dup", "win11/n37", "--allow-chrome", "on"])
        .output()
        .unwrap();
    assert_eq!(dup_peer.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&dup_peer.stderr).contains("已存在指向"));

    // 旧 `abx node cookie` 命令族已移除。
    let old = abx(home.path()).args(["node", "cookie", "list"]).output().unwrap();
    assert!(!old.status.success());

    // enabled 由 peer on/off 控制；权限由 peer set 控制。
    let off_default = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "peer", "off", "win11"])
        .output()
        .unwrap();
    assert!(
        off_default.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&off_default.stderr)
    );
    let list_after_off =
        abx(home.path()).args(["node", "peer", "list", "--json"]).output().unwrap();
    let peer_json: serde_json::Value = serde_json::from_slice(&list_after_off.stdout).unwrap();
    assert_eq!(peer_json["data"]["peers"][0]["enabled"], false);

    let on_default = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "peer", "on", "win11"])
        .output()
        .unwrap();
    assert!(on_default.status.success(), "stderr: {}", String::from_utf8_lossy(&on_default.stderr));

    let set_peer = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "peer", "set", "peer", "--send-cookie", "off", "--allow-chrome", "off"])
        .output()
        .unwrap();
    assert!(set_peer.status.success(), "stderr: {}", String::from_utf8_lossy(&set_peer.stderr));
    let list_after_set =
        abx(home.path()).args(["node", "peer", "list", "--json"]).output().unwrap();
    let peer_json: serde_json::Value = serde_json::from_slice(&list_after_set.stdout).unwrap();
    assert_eq!(peer_json["data"]["peers"][1]["sendCookie"], false);
    assert_eq!(peer_json["data"]["peers"][1]["allowChrome"], false);

    let off_peer = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "peer", "off", "peer"])
        .output()
        .unwrap();
    assert!(off_peer.status.success(), "stderr: {}", String::from_utf8_lossy(&off_peer.stderr));
    let on_peer = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "peer", "on", "peer"])
        .output()
        .unwrap();
    assert!(on_peer.status.success(), "stderr: {}", String::from_utf8_lossy(&on_peer.stderr));
    let remove_peer = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "peer", "remove", "peer"])
        .output()
        .unwrap();
    assert!(
        remove_peer.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&remove_peer.stderr)
    );
    let list_after_remove =
        abx(home.path()).args(["node", "peer", "list", "--json"]).output().unwrap();
    let peer_json: serde_json::Value = serde_json::from_slice(&list_after_remove.stdout).unwrap();
    assert_eq!(peer_json["data"]["peers"].as_array().unwrap().len(), 1);

    // chrome_access 默认 all，可切换为 allowlist 并查看。
    let chrome_show = abx(home.path()).args(["node", "chrome-access"]).output().unwrap();
    assert!(chrome_show.status.success());
    assert!(String::from_utf8_lossy(&chrome_show.stdout).contains("chrome_access = all"));
    let chrome_set =
        abx(home.path()).args(["node", "chrome-access", "allowlist"]).output().unwrap();
    assert!(chrome_set.status.success(), "{}", String::from_utf8_lossy(&chrome_set.stderr));
    let peer_after_chrome =
        abx(home.path()).args(["node", "peer", "list", "--json"]).output().unwrap();
    let peer_json: serde_json::Value = serde_json::from_slice(&peer_after_chrome.stdout).unwrap();
    assert_eq!(peer_json["data"]["chromeAccess"], "allowlist");

    // 可同时连接多个 hub：每个 hub 各自默认生成一个指向自身的 peer。
    let (_lan_home, _lan_guard, lan_addr, lan_uid) = spawn_test_hub("lan", &"d".repeat(64));
    let add_second_hub = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "hub", "add", &lan_addr])
        .output()
        .unwrap();
    assert!(
        add_second_hub.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&add_second_hub.stderr)
    );
    let hubs_json = abx(home.path()).args(["node", "hub", "list", "--json"]).output().unwrap();
    let hubs_value: serde_json::Value = serde_json::from_slice(&hubs_json.stdout).unwrap();
    assert_eq!(hubs_value["data"]["hubs"].as_array().unwrap().len(), 2);
    assert_eq!(hubs_value["data"]["hubs"][1]["name"], "lan");
    assert_eq!(hubs_value["data"]["hubs"][1]["uid"], lan_uid);
    let listed_after_second_hub =
        abx(home.path()).args(["node", "peer", "list", "--json"]).output().unwrap();
    let listed_after_second_hub_json: serde_json::Value =
        serde_json::from_slice(&listed_after_second_hub.stdout).unwrap();
    assert_eq!(listed_after_second_hub_json["data"]["peers"].as_array().unwrap().len(), 2);
    assert_eq!(listed_after_second_hub_json["data"]["peers"][1]["hub"], lan_uid);
    assert_eq!(listed_after_second_hub_json["data"]["peers"][1]["enabled"], true);
    assert_eq!(listed_after_second_hub_json["data"]["peers"][1]["sendCookie"], false);
    assert_eq!(listed_after_second_hub_json["data"]["peers"][0]["sendCookie"], true);
    assert_eq!(listed_after_second_hub_json["data"]["peers"][0]["allowChrome"], false);

    // 移除 hub 时级联清理经由它的 peer。
    let remove_second_hub = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["node", "hub", "remove", "lan"])
        .output()
        .unwrap();
    assert!(
        remove_second_hub.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&remove_second_hub.stderr)
    );
    let hubs_json = abx(home.path()).args(["node", "hub", "list", "--json"]).output().unwrap();
    let hubs_value: serde_json::Value = serde_json::from_slice(&hubs_json.stdout).unwrap();
    assert_eq!(hubs_value["data"]["hubs"].as_array().unwrap().len(), 1);
    let listed_after_removal =
        abx(home.path()).args(["node", "peer", "list", "--json"]).output().unwrap();
    let listed_after_removal_json: serde_json::Value =
        serde_json::from_slice(&listed_after_removal.stdout).unwrap();
    assert_eq!(listed_after_removal_json["data"]["peers"].as_array().unwrap().len(), 1);

    if cfg!(target_os = "macos") {
        assert!(!home.path().join(".config/agentcookie/source.yaml").exists());
        assert!(!home.path().join(".config/agentcookie/targets/win11/source.yaml").exists());
        assert!(home.path().join(".config/agentcookie/blocklist.yaml").exists());
        assert!(home.path().join("Library/LaunchAgents/com.yinhangfeng.abx-node.plist").exists());
        assert!(
            !home
                .path()
                .join("Library/LaunchAgents/com.yinhangfeng.agentcookie-source.win11.plist")
                .exists()
        );
    } else {
        assert!(!home.path().join(".config/agentcookie/sink.yaml").exists());
        for unit in ["abx-watch.service", "abx-node.service"] {
            let path = home.path().join(".config/systemd/user").join(unit);
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.contains("# managed by abx"), "{unit}");
        }
        assert!(!home.path().join(".config/systemd/user/agentcookie-sink.service").exists());
    }

    // 再次 init：幂等、保留已有 hub、不生成配置备份
    let second = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["init", "--as", "node", "--id", "mac-1"])
        .output()
        .unwrap();
    assert!(second.status.success());
    let stdout = String::from_utf8_lossy(&second.stdout);
    if cfg!(target_os = "macos") {
        assert!(stdout.contains("agentcookie 仅用于本机 Chrome 读取"), "{stdout}");
    } else {
        assert!(stdout.contains("systemd 单元已是最新"), "{stdout}");
    }
    let agentcookie_config = home.path().join(".config/agentcookie");
    if agentcookie_config.exists() {
        let config_dir_entries: Vec<String> = fs::read_dir(&agentcookie_config)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!config_dir_entries.iter().any(|n| n.contains(".bak.")), "{config_dir_entries:?}");
    }

    // uninstall 清理 abx 生成的文件
    let un = abx(home.path()).arg("uninstall").output().unwrap();
    assert!(un.status.success(), "stderr: {}", String::from_utf8_lossy(&un.stderr));
    assert!(!home.path().join(".config/abx/config.toml").exists());
    if cfg!(target_os = "macos") {
        assert!(!home.path().join(".config/agentcookie/source.yaml").exists());
        let plist =
            home.path().join("Library/LaunchAgents/com.yinhangfeng.agentcookie-source.win11.plist");
        assert!(!plist.exists(), "uninstall 应清理旧 source LaunchAgent");
    } else {
        assert!(!home.path().join(".config/agentcookie/sink.yaml").exists());
        assert!(!home.path().join(".config/systemd/user/agentcookie-sink.service").exists());
        assert!(!home.path().join(".config/systemd/user/abx-watch.service").exists());
        assert!(!home.path().join(".config/systemd/user/abx-node.service").exists());
    }
    // 服务管理命令必须由测试 shim 接收，而不是触达真实用户服务管理器。
    let shim_log = fs::read_to_string(home.path().join(".abx-test-commands.log")).unwrap();
    if cfg!(target_os = "macos") {
        assert!(shim_log.contains("launchctl "), "{shim_log}");
    } else {
        assert!(shim_log.contains("systemctl --user"), "{shim_log}");
    }
}
#[test]
fn agentcookie_missing_binary_exits_127_with_hint() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).args(["agentcookie", "--version"]).output().unwrap();
    assert_eq!(out.status.code(), Some(127));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("abx init"), "{stderr}");
    assert!(stderr.contains("ABX_AGENTCOOKIE"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn agentcookie_proxy_passes_arguments_and_exit_code() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let fake = home.path().join("my-agentcookie");
    fs::write(&fake, "#!/bin/sh\necho \"args:$*\"\nexit 7\n").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let out = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake)
        .args(["agentcookie", "--version", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "args:--version --json");
}

#[cfg(unix)]
#[test]
fn agentcookie_setup_runs_wizard_verifies_export_and_reports_status() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let fake = home.path().join("setup-agentcookie");
    let log = home.path().join("setup-agentcookie.log");
    fs::write(
        &fake,
        r#"#!/bin/sh
echo "$*" >> "$FAKE_SETUP_LOG"
case "$*" in
  *"wizard set-keychain-access"*)
    if [ "$FAKE_SETUP_FAIL" = "1" ]; then
      echo "synthetic wizard failure" >&2
      exit 9
    fi
    exit 0
    ;;
  *" export"*)
    printf '%s' '[{"name":"sid","value":"synthetic-secret","domain":".example.com","path":"/","secure":true,"httpOnly":true,"sameSite":"Lax","expirationDate":1900000000}]'
    exit 0
    ;;
  *)
    exit 2
    ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

    let out = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake)
        .env("FAKE_SETUP_LOG", &log)
        .args(["agentcookie", "setup"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("授权成功"), "{stdout}");
    assert!(!stdout.contains("synthetic-secret"), "不得输出 cookie 值: {stdout}");
    let log_text = fs::read_to_string(&log).unwrap();
    assert!(log_text.contains("wizard set-keychain-access"), "{log_text}");
    assert!(log_text.contains("export"), "{log_text}");

    let state_path = home.path().join(".cache/abx/cookie-source-state.json");
    let state: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
    assert_eq!(state["status"], "ok");
    assert!(state["lastSuccessAt"].as_i64().is_some());

    let status = abx(home.path()).args(["status", "--json"]).output().unwrap();
    assert!(status.status.success(), "stderr: {}", String::from_utf8_lossy(&status.stderr));
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["data"]["cookieSourceState"]["status"], "ok");
    let human = abx(home.path()).arg("status").output().unwrap();
    assert!(String::from_utf8_lossy(&human.stdout).contains("cookieSourceState: status=ok"));

    // `wizard set-keychain-access` 旧命令形式也走同一 setup 包装并清除暂停状态。
    let out = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake)
        .env("FAKE_SETUP_LOG", &log)
        .args(["agentcookie", "wizard", "set-keychain-access"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    // wizard 失败时不得把状态写成 ok。
    let failed_home = tempfile::tempdir().unwrap();
    let out = abx(failed_home.path())
        .env("ABX_AGENTCOOKIE", &fake)
        .env("FAKE_SETUP_LOG", failed_home.path().join("setup.log"))
        .env("FAKE_SETUP_FAIL", "1")
        .args(["agentcookie", "setup"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(9));
    assert!(!failed_home.path().join(".cache/abx/cookie-source-state.json").exists());
}

#[cfg(unix)]
#[test]
fn agentcookie_setup_help_prints_usage() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).args(["agentcookie", "setup", "--help"]).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("abx agentcookie setup"), "{stdout}");
    assert!(stdout.contains("wizard set-keychain-access"), "{stdout}");
}

#[test]
fn skill_show_prints_abx_skill_without_installing() {
    let home = tempfile::tempdir().unwrap();
    let abx_skill = home.path().join(".agents/skills/abx/SKILL.md");
    let browser_skill = home.path().join(".agents/skills/agent-browser/SKILL.md");
    let out = abx(home.path()).args(["skill", "show"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with("---\nname: abx\n"), "{stdout}");
    assert!(
        stdout.contains(
            "description: Set up and operate abx node networks (hub/node), Chrome cookie sync, and remote Chrome through abw."
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("allowed-tools: Bash(abx:*), Bash(abw:*), Bash(npm:*), Bash(ssh:*)"),
        "{stdout}"
    );
    assert!(stdout.contains("## 接通机器（安装 → hub → node → 审批）"), "{stdout}");
    assert!(stdout.contains("## 使用已接通的链路"), "{stdout}");
    assert!(stdout.contains("## 诊断"), "{stdout}");
    assert!(stdout.contains("## 边界"), "{stdout}");
    assert!(stdout.contains("abx init --as hub"), "{stdout}");
    assert!(stdout.contains("abx hub approve"), "{stdout}");
    assert!(stdout.contains("<!-- managed by abx -->"), "{stdout}");
    assert!(stdout.ends_with('\n'), "skill show 输出应以换行结尾");
    assert!(!stdout.contains("name: agent-browser"), "{stdout}");
    assert!(!abx_skill.exists(), "abx 自身 skill 不应安装落盘");
    assert!(!browser_skill.exists(), "abx skill show 不应安装改版 skill");

    let help = abx(home.path()).args(["--help"]).output().unwrap();
    assert!(String::from_utf8_lossy(&help.stdout).contains("abx skill show"));
    let skill_help = abx(home.path()).args(["skill", "--help"]).output().unwrap();
    let help_text = String::from_utf8_lossy(&skill_help.stdout);
    assert!(help_text.contains("show"), "{help_text}");
    assert!(!help_text.contains("install"), "{help_text}");
    let removed = abx(home.path()).args(["skill", "install"]).output().unwrap();
    assert!(!removed.status.success(), "abx skill install 应已移除");
}

#[test]
fn skill_show_json_returns_abx_skill_content() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).args(["skill", "show", "--json"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["name"], "abx");
    assert_eq!(value["data"]["source"], "embedded");
    assert!(value["data"]["content"].as_str().unwrap().starts_with("---\nname: abx\n"));
    assert!(value["data"].get("path").is_none(), "abx 自身 skill 不安装，无 path");
}

#[test]
fn abw_skill_install_dry_run_then_force_backup_and_uninstall_restore() {
    let home = tempfile::tempdir().unwrap();
    let skill = home.path().join(".agents/skills/agent-browser/SKILL.md");
    let dry = abw(home.path()).args(["skill", "install", "--dry-run"]).output().unwrap();
    assert!(dry.status.success(), "stderr: {}", String::from_utf8_lossy(&dry.stderr));
    let stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(stdout.contains("[dry-run]"), "{stdout}");
    assert!(stdout.contains("SKILL.md"), "{stdout}");
    assert!(!skill.exists(), "dry-run 不应创建 skill");

    let out = abw(home.path()).args(["skill", "install"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = fs::read_to_string(&skill).unwrap();
    assert!(text.starts_with("---\nname: agent-browser\n"), "{text}");
    assert!(text.contains("Bash(abw:*)"), "{text}");
    assert!(text.contains("## abx 扩展"), "{text}");
    assert!(text.contains("abw --session-scope worktree open https://example.com"), "{text}");
    assert!(text.contains("ABX_SESSION_SCOPE=worktree"), "{text}");
    assert!(text.contains("abw skills get core"), "{text}");
    assert!(text.contains("abx hub approve"), "{text}");
    assert!(text.contains("abw --cdp node://"), "{text}");
    assert!(text.contains("abx node peer list"), "{text}");
    assert!(text.contains("abx node chrome-access"), "{text}");
    assert!(!text.contains("abx node cookie"), "扩展段不应再包含已删除的 abx node cookie: {text}");
    assert!(
        !text.contains("abx node hub cookie"),
        "扩展段不应再包含已删除的 abx node hub cookie: {text}"
    );
    assert!(text.contains("<!-- managed by abx -->"), "{text}");
    assert!(!text.contains("Bash(agent-browser:*)"), "{text}");

    // abx skill show 展示的仍是 abx 自身 skill，与改版 agent-browser skill 不同
    let shown = abx(home.path()).args(["skill", "show"]).output().unwrap();
    let shown_text = String::from_utf8_lossy(&shown.stdout);
    assert!(shown_text.starts_with("---\nname: abx\n"), "{shown_text}");
    assert_ne!(shown_text, text);
    assert!(!home.path().join(".agents/skills/abx/SKILL.md").exists());

    // 未 --force：拒绝覆盖
    let again = abw(home.path()).args(["skill", "install"]).output().unwrap();
    assert_eq!(again.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&again.stderr).contains("--force"));

    // 改写用户原文件后 --force 会备份，uninstall 恢复备份
    fs::write(&skill, "CUSTOM OLD SKILL").unwrap();
    let forced = abw(home.path()).args(["skill", "install", "--force"]).output().unwrap();
    assert!(forced.status.success(), "stderr: {}", String::from_utf8_lossy(&forced.stderr));
    assert!(fs::read_to_string(&skill).unwrap().contains("<!-- managed by abx -->"));

    let un = abw(home.path()).args(["skill", "uninstall"]).output().unwrap();
    assert!(un.status.success(), "stderr: {}", String::from_utf8_lossy(&un.stderr));
    assert_eq!(fs::read_to_string(&skill).unwrap(), "CUSTOM OLD SKILL");
}

#[test]
fn doctor_json_lists_expected_checks() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).args(["doctor", "--json"]).output().unwrap();
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(value["ok"].is_boolean());
    let checks = value["data"]["checks"].as_array().unwrap();
    let names: Vec<&str> = checks.iter().map(|c| c["name"].as_str().unwrap()).collect();
    for expected in ["config", "sidecar", "state", "registry", "skill"] {
        assert!(names.contains(&expected), "missing {expected}: {names:?}");
    }
    assert!(!names.contains(&"agentcookie"), "默认 off 节点不应检查 agentcookie: {names:?}");
    assert!(checks.iter().all(|c| matches!(c["status"].as_str(), Some("ok" | "warn" | "fail"))));
    assert_eq!(out.status.code(), Some(i32::from(value["ok"] == false)));

    // sink 节点也不需要 agentcookie。
    fs::create_dir_all(home.path().join(".config/abx")).unwrap();
    fs::write(
        home.path().join(".config/abx/config.toml"),
        "[node]\nid = \"sink-1\"\ncookie_sync = \"sink\"\n",
    )
    .unwrap();
    let out = abx(home.path()).args(["doctor", "--json"]).output().unwrap();
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let names: Vec<&str> = value["data"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(!names.contains(&"agentcookie"), "sink 节点不应检查 agentcookie: {names:?}");

    // source 节点缺少 agentcookie 时应告警。
    fs::write(
        home.path().join(".config/abx/config.toml"),
        "[node]\nid = \"mac-1\"\ncookie_sync = \"source\"\n",
    )
    .unwrap();
    let out = abx(home.path()).args(["doctor", "--json"]).output().unwrap();
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let check = value["data"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "agentcookie")
        .expect("source 节点应包含 agentcookie 检查");
    assert_eq!(check["status"], "warn");
    assert!(check["detail"].as_str().unwrap().contains("source 节点"));
}

#[test]
fn status_json_and_human_summary() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).args(["status", "--json"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["state"]["exists"], false);
    assert_eq!(value["data"]["sidecar"]["exists"], false);
    assert_eq!(value["data"]["registry"]["entries"], 0);
    assert!(value["data"]["node"]["cookieSync"].is_string());
    assert!(value["data"].get("remote").is_none());
    assert_eq!(value["data"]["skill"]["installed"], false);
    assert!(value["data"]["lastInject"].is_null());

    let human = abx(home.path()).arg("status").output().unwrap();
    assert!(human.status.success());
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(stdout.contains("state: 不存在"), "{stdout}");
    assert!(stdout.contains("node: id=-"), "{stdout}");
    assert!(stdout.contains("cookie_sync=off"), "{stdout}");
}

#[test]
fn abw_skill_uninstall_dry_run_keeps_file() {
    let home = tempfile::tempdir().unwrap();
    let install = abw(home.path()).args(["skill", "install"]).output().unwrap();
    assert!(install.status.success(), "stderr: {}", String::from_utf8_lossy(&install.stderr));
    let path = home.path().join(".agents/skills/agent-browser/SKILL.md");
    assert!(path.exists());
    let dry = abw(home.path()).args(["skill", "uninstall", "--dry-run"]).output().unwrap();
    assert!(dry.status.success(), "stderr: {}", String::from_utf8_lossy(&dry.stderr));
    assert!(String::from_utf8_lossy(&dry.stdout).contains("[dry-run]"));
    assert!(path.exists(), "dry-run 不应删除 skill");
    let real = abw(home.path()).args(["skill", "uninstall"]).output().unwrap();
    assert!(real.status.success(), "stderr: {}", String::from_utf8_lossy(&real.stderr));
    assert!(!path.exists());
}

#[test]
fn abw_skill_uninstall_preserves_unmanaged_file() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(".agents/skills/agent-browser/SKILL.md");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "USER OWN SKILL").unwrap();
    let out = abw(home.path()).args(["skill", "uninstall"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("保留非 abx 管理的 skill"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "USER OWN SKILL");
}

#[cfg(unix)]
#[test]
fn abw_help_and_cdp_node_requires_hub_config() {
    let out = Command::new(env!("CARGO_BIN_EXE_abw")).arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--cdp node://"), "{stdout}");
    assert!(stdout.contains("abw skill install"), "{stdout}");

    let skill_help =
        Command::new(env!("CARGO_BIN_EXE_abw")).args(["skill", "--help"]).output().unwrap();
    assert!(skill_help.status.success());
    let skill_help = String::from_utf8_lossy(&skill_help.stdout);
    assert!(skill_help.contains("abw skill install"), "{skill_help}");
    assert!(skill_help.contains("abw skill uninstall"), "{skill_help}");
    assert!(skill_help.contains("--force"), "{skill_help}");

    let home = tempfile::tempdir().unwrap();
    let out = abw_with_fake_browser(home.path())
        .args(["--cdp", "node://mac-1", "open", "https://x"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("abx node hub add"), "{stderr}");
}

#[test]
fn init_node_role_dry_run_validates_and_plans_service() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path())
        .args(["init", "--as", "node", "--dry-run", "--id", "mac-1"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[dry-run]"), "{stdout}");
    assert!(!home.path().join(".config/abx/config.toml").exists());
}

#[test]
fn abw_cdp_node_rejects_conflicting_endpoint_flags() {
    let home = tempfile::tempdir().unwrap();
    let cases: Vec<(Vec<&str>, &str)> = vec![
        (vec!["--cdp", "9222"], "不能再指定另一个 `--cdp`"),
        (vec!["--auto-connect"], "不能与 --auto-connect 同时使用"),
        (vec!["--no-cookie-sync"], "不能与 Cookie 参数"),
        (vec!["--state", "/mine.json"], "不能与显式 --state"),
    ];
    for (extra, needle) in cases {
        let mut argv = vec!["--cdp", "node://mac-1"];
        argv.extend(extra);
        argv.extend(["open", "https://x"]);
        let out = abw_with_fake_browser(home.path()).args(&argv).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "argv={argv:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(needle), "argv={argv:?}, stderr={stderr}");
    }

    // --pin-tab / --no-pin-tab 不再参与冲突校验：只在缺 hub 配置时失败，
    // 不能报“不能与 --pin-tab 同时使用”。
    for flag in ["--pin-tab", "--no-pin-tab"] {
        let out = abw_with_fake_browser(home.path())
            .args(["--cdp", "node://mac-1", flag, "open", "https://x"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("不能与 --pin-tab"), "{stderr}");
        assert!(!stderr.contains("不能与 --no-pin-tab"), "{stderr}");
        assert!(stderr.contains("abx node hub add"), "{stderr}");
    }
}

#[test]
fn abw_cdp_node_rejects_malformed_spec_before_launch() {
    let home = tempfile::tempdir().unwrap();
    for bad in ["node://mac-1:abc", "node://a:b:1", "node://mac-1:", "node://-h", "node://"] {
        let out = abw(home.path()).args(["--cdp", bad, "open", "https://x"]).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "bad={bad}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("node://"), "bad={bad}, stderr={stderr}");
    }
    // --cdp 缺值
    let out = abw(home.path()).args(["--cdp"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("缺少取值"));
}

#[test]
fn connect_rejects_empty_node_id() {
    let home = tempfile::tempdir().unwrap();
    let out =
        abx(home.path()).args(["connect", "--node", "", "--hub", "127.0.0.1:1"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--node 不能为空"));
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备 fake agentcookie 失败即 panic")]
fn write_fake_agentcookie(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    fs::write(
        path,
        r#"#!/bin/sh
if [ -n "$FAKE_AGENTCOOKIE_LOG" ]; then echo call >> "$FAKE_AGENTCOOKIE_LOG"; fi
if [ -n "$FAKE_AGENTCOOKIE_ARGV" ]; then printf '%s\n' "$@" > "$FAKE_AGENTCOOKIE_ARGV"; fi
if [ "$FAKE_AGENTCOOKIE_FAIL" = "1" ]; then
  echo "synthetic export failure" >&2
  exit 1
fi
if [ -n "$FAKE_AGENTCOOKIE_INVALID" ]; then
  echo "not-json"
  exit 0
fi
printf '%s' "${FAKE_AGENTCOOKIE_JSON:-[]}"
"#,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn abw_source_role_does_not_export_or_inject_local_cookies() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "source");
    let fake_browser = home.path().join("fake-agent-browser");
    write_fake_browser(&fake_browser);
    let fake_agentcookie = home.path().join("fake-agentcookie");
    write_fake_agentcookie(&fake_agentcookie);
    let log = home.path().join("agentcookie.log");
    let state_path = home.path().join(".cache/abx/state.json");

    // source 角色不再让 abw 读取本机 Chrome：默认不注入 state，也不调用 agentcookie。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake_browser)
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_AGENTCOOKIE_LOG", &log)
        .args(["--session", "local-s1", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_argv(home.path()),
        vec!["--session", "local-s1", "open", "https://example.com"]
    );
    assert!(!log.exists(), "source 角色默认 abw 不应调用本机 agentcookie");
    assert!(!state_path.exists(), "source 角色默认 abw 不应生成本机 state");
    // 普通命令不写注册表（不再把 session 记成 disabled）。
    assert!(!home.path().join(".cache/abx/sessions.json").exists(), "普通命令不应写注册表");

    // 同机登录态交给 agent-browser 原生 --profile：abw 透传，不追加 --state。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake_browser)
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_AGENTCOOKIE_LOG", &log)
        .args(["--session", "local-profile", "--profile", "Default", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_argv(home.path()),
        vec!["--session", "local-profile", "--profile", "Default", "open", "https://example.com"]
    );
    assert!(!log.exists());
    assert!(!state_path.exists());
}

#[cfg(unix)]
#[test]
fn abw_rejects_local_and_legacy_cookie_selectors_with_migration_hint() {
    let home = tempfile::tempdir().unwrap();
    let cfg_dir = home.path().join(".config/abx");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.toml"), "[node]\nid = \"mac-local\"\ncookie_sync = \"sink\"\n")
        .unwrap();
    let fake_browser = home.path().join("fake-agent-browser");
    write_fake_browser(&fake_browser);
    let fake_agentcookie = home.path().join("fake-agentcookie");
    write_fake_agentcookie(&fake_agentcookie);
    let log = home.path().join("agentcookie.log");
    create_sidecar(
        &home.path().join(".agentcookie/cookies-plain.db"),
        &[(".example.com", "sid", "synthetic-sink-cookie", 1)],
    );

    // 非法 @local 与本机 node id 都不能经 node: 命名空间选择，并提示原生 --profile。
    for profile in ["node:@local", "node:mac-local"] {
        let out = abw(home.path())
            .env("ABX_AGENT_BROWSER", &fake_browser)
            .env("ABX_AGENTCOOKIE", &fake_agentcookie)
            .env("FAKE_ARGV", home.path().join("argv.txt"))
            .env("FAKE_AGENTCOOKIE_LOG", &log)
            .args([
                "--profile",
                profile,
                "--session",
                "local-reject",
                "open",
                "https://example.com",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "profile={profile}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("--profile"), "{stderr}");
        assert!(stderr.contains("本机") || stderr.contains("source uid"), "{stderr}");
        assert!(!home.path().join("argv.txt").exists(), "拒绝时不应启动浏览器");
    }

    // 旧 --cookie-source 选项与 ABX_COOKIE_SOURCE 环境变量都已移除，给出迁移提示。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake_browser)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--cookie-source", "mac-2", "--session", "legacy-cli", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--cookie-source` 已移除"), "{stderr}");
    assert!(stderr.contains("--profile node:<source-uid>"), "{stderr}");
    assert!(!home.path().join("argv.txt").exists());

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake_browser)
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .env("ABX_COOKIE_SOURCE", "@local")
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_AGENTCOOKIE_LOG", &log)
        .args(["--session", "local-env", "open", "https://example.com"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("ABX_COOKIE_SOURCE 已移除"), "{stderr}");
    assert!(stderr.contains("--profile node:<source-uid>"), "{stderr}");
    assert!(!log.exists(), "不应回退读取本机 Chrome");
    assert!(!home.path().join(".cache/abx/states/@local.json").exists());
    assert!(!home.path().join("argv.txt").exists());
}

#[cfg(unix)]
#[test]
fn abw_env_no_cookie_sync_is_inert_and_strict_without_selector_warns() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_fake_browser(&fake);
    let sources_dir = home.path().join(".agentcookie/sources");
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "default-cookie", 1)]);
    create_source_sidecar(home.path(), "mac-2", &[(".example.com", "sid", "second-cookie", 1)]);
    fs::write(sources_dir.join("default"), "mac-1\n").unwrap();

    // ABX_NO_COOKIE_SYNC 已移除：不再影响行为，只提示一次；显式选择器照常生效。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("ABX_NO_COOKIE_SYNC", "1")
        .args(["--state", "node:mac-2", "--session", "s4", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(read_argv(home.path())[0], "--state");
    assert_eq!(read_registry(home.path())["sessions"]["s4"]["cookieSource"], "mac-2");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("已不再影响行为"), "stderr: {stderr}");

    // 单独设置 env 也不再把 session 记成 disabled（普通命令不写注册表）。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("ABX_NO_COOKIE_SYNC", "1")
        .args(["--session", "env-off", "open"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(read_argv(home.path()), vec!["--session", "env-off", "open"]);
    assert_eq!(read_registry(home.path())["sessions"].get("env-off"), None);

    // env 与 --strict-cookie-sync 不再互斥；strict 没有选择器时只提示已忽略。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("ABX_NO_COOKIE_SYNC", "1")
        .args(["--strict-cookie-sync", "--session", "env-strict", "open"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("已不再影响行为"), "stderr: {stderr}");
    assert!(stderr.contains("没有可校验的 Cookie 准备步骤"), "stderr: {stderr}");
}

#[cfg(unix)]
#[test]
fn abw_profile_node_validation_and_explicit_state_conflicts() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "source");
    let fake_browser = home.path().join("fake-agent-browser");
    write_fake_browser(&fake_browser);

    for profile in ["node:default", "node:", "node:bad/source", "node:@other"] {
        let out = abw(home.path())
            .env("ABX_AGENT_BROWSER", &fake_browser)
            .args(["--profile", profile, "--session", "bad-profile", "open"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "profile={profile}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("--profile node:<source-uid>"), "{stderr}");
    }

    // 显式 --state 与节点 profile 互斥；env AGENT_BROWSER_STATE 同理。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake_browser)
        .args(["--profile", "node:mac-2", "--state", "custom.json", "--session", "s1", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake_browser)
        .env("AGENT_BROWSER_STATE", "custom.json")
        .args(["--profile", "node:mac-2", "--session", "s1", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("AGENT_BROWSER_STATE"));

    // 显式 --state 时忽略已移除的 ABX_COOKIE_SOURCE（不影响显式 state 命令）。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake_browser)
        .env("ABX_COOKIE_SOURCE", "default")
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state", "custom.json", "--session", "explicit", "open"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_argv(home.path()),
        vec!["--state", "custom.json", "--session", "explicit", "open"]
    );
    assert_eq!(read_registry(home.path())["sessions"]["explicit"]["cookieSync"], false);
}

#[cfg(unix)]
#[test]
fn abw_profile_node_reports_missing_source_and_rejects_unsafe_profile_paths() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    let log = home.path().join("browser.log");

    // 不存在的 source：--profile 与 --state 同样给出迁移提示并列出可用 source。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .args(["--profile", "node:missing", "--session", "s1", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("未知的 cookie source `missing`"), "{stderr}");
    assert!(stderr.contains("--state node:<source-uid>"), "{stderr}");
    assert!(stderr.contains("--profile node:<source-uid>"), "{stderr}");
    assert!(!log.exists());

    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "cookie", 1)]);
    mark_default_source(home.path(), "mac-1");
    let node_profiles = home.path().join(".local/share/abx/profiles/node");
    fs::create_dir_all(&node_profiles).unwrap();

    // 目标路径是普通文件：拒绝使用并退出 1。
    let file_target = node_profiles.join("mac-1");
    fs::write(&file_target, b"not a dir").unwrap();
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .args(["--profile", "node:mac-1", "--session", "s1", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("不是目录"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!log.exists(), "非法 profile 路径不应启动浏览器");

    // 目标路径是符号链接：无论指向目录还是文件都拒绝。
    fs::remove_file(&file_target).unwrap();
    let real_dir = home.path().join("real-profile-dir");
    fs::create_dir_all(&real_dir).unwrap();
    symlink(&real_dir, &file_target).unwrap();
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_LOG", &log)
        .args(["--profile", "node:mac-1", "--session", "s1", "open"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("符号链接"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!log.exists(), "符号链接 profile 不应启动浏览器");
}

#[cfg(unix)]
#[test]
fn abw_sink_snapshot_failure_warns_or_fails_strict() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake_browser = home.path().join("fake-agent-browser");
    write_fake_browser(&fake_browser);
    let sidecar = home.path().join(".agentcookie/sources/mac-2/cookies-plain.db");
    fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
    fs::write(&sidecar, b"not a sqlite database").unwrap();

    // 快照读取失败：默认告警、跳过 bootstrap，用本地/空 profile 仍启动浏览器。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake_browser)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args([
            "--profile",
            "node:mac-2",
            "--session",
            "sink-bad-snapshot",
            "open",
            "https://example.com",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let profile_dir = home.path().join(".local/share/abx/profiles/node/mac-2");
    let canonical_profile = fs::canonicalize(&profile_dir).unwrap();
    assert_eq!(
        read_argv(home.path()),
        vec![
            "--profile".to_string(),
            canonical_profile.to_string_lossy().into_owned(),
            "--session".to_string(),
            "sink-bad-snapshot".to_string(),
            "open".to_string(),
            "https://example.com".to_string(),
        ]
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("刷新 cookie state 失败"), "{stderr}");
    assert!(!home.path().join(".cache/abx/states/mac-2.json").exists());

    // strict：快照刷新失败直接退出 1，不启动浏览器。
    let _ = fs::remove_file(home.path().join("argv.txt"));
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake_browser)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args([
            "--profile",
            "node:mac-2",
            "--strict-cookie-sync",
            "--session",
            "sink-strict",
            "open",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("刷新 cookie state 失败"));
    assert!(
        !read_argv(home.path()).iter().any(|arg| arg == "sink-strict"),
        "strict 失败不应启动浏览器"
    );
}

#[cfg(unix)]
#[test]
fn abw_source_role_ignores_cookie_env_with_external_targets() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "source");
    let fake_browser = home.path().join("fake-agent-browser");
    fs::write(
        &fake_browser,
        r#"#!/bin/sh
if [ "$1" = "session" ] && [ "$2" = "list" ] && [ "$3" = "--json" ]; then
  echo '{"success":true,"data":{"sessions":["running"]}}'
  exit 0
fi
if [ -n "$FAKE_ARGV" ]; then printf '%s\n' "$@" > "$FAKE_ARGV"; fi
exit 0
"#,
    )
    .unwrap();
    fs::set_permissions(&fake_browser, fs::Permissions::from_mode(0o755)).unwrap();
    let fake_agentcookie = home.path().join("fake-agentcookie");
    write_fake_agentcookie(&fake_agentcookie);
    let log = home.path().join("agentcookie.log");

    // 已运行 session 不注入 state/不读取本机 Chrome。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake_browser)
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_AGENTCOOKIE_LOG", &log)
        .args(["--session", "running", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(read_argv(home.path()), vec!["--session", "running", "open", "https://example.com"]);
    assert!(!log.exists(), "不应读取本机 Chrome");
    assert!(!home.path().join(".cache/abx/state.json").exists());

    // 外部 Chrome 目标忽略已移除的历史 Cookie 环境变量，直接走 external。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake_browser)
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .env("ABX_COOKIE_SOURCE", "@local")
        .env("FAKE_AGENTCOOKIE_LOG", &log)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--cdp", "9222", "--session", "ext-local", "open"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(read_argv(home.path()), vec!["--cdp", "9222", "--session", "ext-local", "open"]);
    assert!(!log.exists(), "外部目标不应读取本机 Chrome");
    assert_eq!(read_registry(home.path())["sessions"]["ext-local"]["kind"], "external");
    assert!(read_registry(home.path())["sessions"]["ext-local"].get("cookieSource").is_none());
}

#[cfg(unix)]
fn wait_for<F: FnMut() -> bool>(mut check: F, timeout: Duration, what: &str) {
    let deadline = Instant::now() + timeout;
    while !check() {
        assert!(Instant::now() < deadline, "等待超时: {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[cfg(unix)]
fn wait_port_open(addr: std::net::SocketAddr, timeout: Duration, what: &str) {
    wait_for(
        || TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok(),
        timeout,
        what,
    );
}

/// 等待监听端口；若子进程先退出，带上 stderr 直接失败，避免只看到“等待超时”。
#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：查询子进程状态失败即 panic")]
fn wait_port_open_child(
    addr: std::net::SocketAddr,
    child: &mut Child,
    timeout: Duration,
    what: &str,
) {
    let deadline = Instant::now() + timeout;
    loop {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok() {
            return;
        }
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            panic!("{what}: 子进程提前退出 {status:?}，stderr={stderr}");
        }
        assert!(Instant::now() < deadline, "等待超时: {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[cfg(unix)]
fn hub_lookup_online(addr: &str, token: &str, node_id: &str) -> bool {
    let Ok(mut stream) = TcpStream::connect(addr) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let req = format!(
        "{{\"type\":\"lookup\",\"token\":\"{token}\",\"node_id\":\"{node_id}\",\"req_id\":\"probe\"}}\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut reader = std::io::BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return false;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
        return false;
    };
    value["type"] == "lookup_ok" && value["online"] == true
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "端到端测试：准备/读取失败即 panic")]
fn start_echo_server() -> (u16, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            std::thread::spawn(move || {
                let mut buf = [0_u8; 1024];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 || stream.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    (port, handle)
}

#[cfg(unix)]
struct ForwarderCleanupGuard(std::path::PathBuf);

#[cfg(unix)]
impl Drop for ForwarderCleanupGuard {
    fn drop(&mut self) {
        let _ = abx::forwarder::stop_all_forwarders(&self.0);
    }
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备 node/hub 端到端环境失败即 panic")]
fn setup_node_chrome_net() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    ChildGuard,
    ChildGuard,
    u16,
    String,
    std::sync::MutexGuard<'static, ()>,
) {
    // 同一测试进程内的节点网络用例串行执行：hub/node/forwarder 都真实监听端口，
    // 并行跑会互相抢资源，导致连接被拒绝或转发器启动超时。
    static NODE_NET_LOCK: Mutex<()> = Mutex::new(());
    let net_lock = NODE_NET_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let home = tempfile::tempdir().unwrap();
    let hub_home = tempfile::tempdir().unwrap();
    let (echo_port, _echo_thread) = start_echo_server();
    let hub_port = free_port();
    let node_port = free_port();
    let hub_addr = format!("127.0.0.1:{hub_port}");
    let node_addr = format!("127.0.0.1:{node_port}");

    let cfg_dir = home.path().join(".config/abx");
    fs::create_dir_all(&cfg_dir).unwrap();
    let root_key = "a".repeat(64);
    let derived_key = abx::tunnel::enroll::derive_hub_node_key(&root_key, "win11");
    let cfg = format!(
        "[remote]\nport = {echo_port}\n\n[node]\nid = \"mac-1\"\nlisten = \"127.0.0.1:0\"\nnetwork_token = \"secret\"\nallowed_ports = [{echo_port}]\nnode_key = \"{root_key}\"\n\n[[node.hubs]]\nname = \"win11\"\naddress = \"{hub_addr}\"\nnetwork_token = \"secret\"\n"
    );
    fs::write(cfg_dir.join("config.toml"), &cfg).unwrap();
    let hub_cfg_dir = hub_home.path().join(".config/abx");
    fs::create_dir_all(&hub_cfg_dir).unwrap();
    fs::write(
        hub_cfg_dir.join("config.toml"),
        format!(
            "[remote]\nport = {echo_port}\n\n[node]\nrole = \"hub\"\nid = \"win11\"\ndescription = \"测试 hub：Chrome 与 cookie sink\"\nlisten = \"{hub_addr}\"\nnetwork_token = \"secret\"\nnode_key = \"{}\"\ncookie_sync = \"off\"\nallowed_ports = [{echo_port}]\n",
            "b".repeat(64)
        ),
    )
    .unwrap();
    let nodes_path = hub_home.path().join(".local/share/abx/hub-nodes.json");
    fs::create_dir_all(nodes_path.parent().unwrap()).unwrap();
    fs::write(
        &nodes_path,
        serde_json::json!({
            "version": 1,
            "nodes": [
                {
                    "node_id": "mac-1",
                    "key_hash": abx::tunnel::enroll::key_hash(&derived_key),
                    "status": "approved",
                    "listen_port": 7940,
                    "last_addr": null,
                    "created_at": 1,
                    "updated_at": 1
                }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let hub_chrome_data = hub_home.path().join("chrome-data");
    fs::create_dir_all(&hub_chrome_data).unwrap();
    fs::write(
        hub_chrome_data.join("DevToolsActivePort"),
        format!("{echo_port}\n/devtools/browser/test-uuid\n"),
    )
    .unwrap();
    let mut hub_child = abx(hub_home.path())
        .args(["hub"])
        .env("ABX_CHROME_USER_DATA_DIR", &hub_chrome_data)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_port_open_child(
        hub_addr.parse().unwrap(),
        &mut hub_child,
        Duration::from_secs(10),
        "hub 监听",
    );
    let hub = ChildGuard(hub_child);
    let mut node_child = abx(home.path())
        .args(["node", "--id", "mac-1", "--listen", &node_addr, "--advertise", &node_addr])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_port_open_child(
        node_addr.parse().unwrap(),
        &mut node_child,
        Duration::from_secs(10),
        "node 监听",
    );
    let node = ChildGuard(node_child);
    wait_for(
        || hub_lookup_online(&hub_addr, "secret", "mac-1"),
        Duration::from_secs(10),
        "node 注册到 hub",
    );
    (home, hub_home, hub, node, echo_port, hub_addr, net_lock)
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, clippy::expect_used, reason = "端到端测试：准备/断言失败即 panic")]
fn read_cdp_value(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap();
    let argv: Vec<&str> = text.lines().collect();
    let idx = argv.iter().position(|arg| *arg == "--cdp").expect("argv 应包含 --cdp");
    argv[idx + 1].to_string()
}

/// 连接并回显一次。`abx connect` / `--node` 的本地监听可能先于上游隧道就绪，
/// 首次读写会 `ConnectionReset`，因此在超时内重试，避免把启动竞态当成功能失败。
#[cfg(unix)]
fn echo_roundtrip(port: u16, payload: &[u8]) {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let attempt = (|| -> std::io::Result<Vec<u8>> {
            let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(200))?;
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            stream.write_all(payload)?;
            let mut buf = vec![0_u8; payload.len()];
            stream.read_exact(&mut buf)?;
            Ok(buf)
        })();
        match attempt {
            Ok(buf) if buf == payload => return,
            Ok(buf) => panic!("回显内容不匹配（127.0.0.1:{port}）: {buf:?}"),
            Err(err) if Instant::now() >= deadline => {
                panic!("回显超时（127.0.0.1:{port}）: {err}");
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "端到端验证同 session 复用、不同 session 隔离、close 清理与空闲回收"
)]
fn abw_node_forwarder_reuses_endpoint_and_cleans_up_on_close() {
    let (home, _hub_home, _hub, _node, echo_port, _hub_addr, _net_lock) = setup_node_chrome_net();
    let cache_dir = home.path().join(".cache/abx");
    let _cleanup = ForwarderCleanupGuard(cache_dir.clone());
    let fake = home.path().join("fake-browser.sh");
    write_fake_browser(&fake);

    let argv_one = home.path().join("argv-one.txt");
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv_one)
        .args(["--cdp", "node://hub", "--session", "reuse-a", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let first = read_cdp_value(&argv_one);
    let first_port: u16 = first
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|rest| rest.split('/').next())
        .expect("应展开本地 ws 端点")
        .parse()
        .unwrap();
    assert_ne!(first_port, echo_port);
    let meta_one =
        abx::forwarder::read_session_metadata(&cache_dir, "reuse-a").expect("应写入元数据");
    assert_eq!(meta_one.port, first_port);
    echo_roundtrip(first_port, b"first-session");

    let argv_two = home.path().join("argv-two.txt");
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv_two)
        .args(["--cdp", "node://hub", "--session", "reuse-a", "snapshot", "-i"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(read_cdp_value(&argv_two), first, "同 session 后续命令应复用同一 ws 端点与端口");
    let meta_two =
        abx::forwarder::read_session_metadata(&cache_dir, "reuse-a").expect("元数据仍在");
    assert_eq!(meta_two.pid, meta_one.pid, "不应重启转发器子进程");
    assert_eq!(meta_two.port, first_port);
    echo_roundtrip(first_port, b"second-command");

    // 不同 session 各自独立，不共享同一本地端口。
    let argv_b = home.path().join("argv-b.txt");
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv_b)
        .args(["--cdp", "node://hub", "--session", "reuse-b", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let second_port: u16 = read_cdp_value(&argv_b)
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|rest| rest.split('/').next())
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(second_port, first_port);
    echo_roundtrip(second_port, b"other-session");

    // close 只清理对应 session 的转发器，另一个 session 保持可用。
    let argv_close = home.path().join("argv-close.txt");
    let close_out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv_close)
        .args(["--cdp", "node://hub", "--session", "reuse-a", "close"])
        .output()
        .unwrap();
    assert!(close_out.status.success(), "stderr: {}", String::from_utf8_lossy(&close_out.stderr));
    let close_argv = fs::read_to_string(&argv_close).unwrap();
    assert!(close_argv.lines().any(|arg| arg == "close"), "{close_argv}");
    assert!(!close_argv.contains("--cdp"), "close 不应为转发器展开 --cdp: {close_argv}");
    assert!(abx::forwarder::read_session_metadata(&cache_dir, "reuse-a").is_none());
    assert!(TcpStream::connect(("127.0.0.1", first_port)).is_err(), "close 后端口应释放");
    assert!(abx::forwarder::read_session_metadata(&cache_dir, "reuse-b").is_some());
    echo_roundtrip(second_port, b"after-close");

    // close --all 清理全部 session 转发器。
    let close_all = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", home.path().join("argv-close-all.txt"))
        .args(["close", "--all"])
        .output()
        .unwrap();
    assert!(close_all.status.success(), "stderr: {}", String::from_utf8_lossy(&close_all.stderr));
    assert!(abx::forwarder::read_session_metadata(&cache_dir, "reuse-b").is_none());
    assert!(TcpStream::connect(("127.0.0.1", second_port)).is_err(), "close --all 后端口应释放");

    // 空闲回收：无活跃连接超过 TTL 后自动退出并清理元数据。
    let argv_idle = home.path().join("argv-idle.txt");
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "1")
        .env("FAKE_ARGV", &argv_idle)
        .args(["--cdp", "node://hub", "--session", "idle-session", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let idle_port: u16 = read_cdp_value(&argv_idle)
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|rest| rest.split('/').next())
        .unwrap()
        .parse()
        .unwrap();
    wait_for(
        || abx::forwarder::read_session_metadata(&cache_dir, "idle-session").is_none(),
        Duration::from_secs(4),
        "空闲转发器退出并清理元数据",
    );
    assert!(TcpStream::connect(("127.0.0.1", idle_port)).is_err());
}

#[cfg(unix)]
#[test]
fn abw_node_close_failure_still_cleans_forwarder() {
    let (home, _hub_home, _hub, _node, echo_port, _hub_addr, _net_lock) = setup_node_chrome_net();
    let cache_dir = home.path().join(".cache/abx");
    let _cleanup = ForwarderCleanupGuard(cache_dir.clone());
    let fake = home.path().join("fake-browser-close-fail.sh");
    write_fake_browser(&fake);

    let argv_open = home.path().join("argv-open.txt");
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv_open)
        .args(["--cdp", "node://hub", "--session", "close-fail", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let port: u16 = read_cdp_value(&argv_open)
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|rest| rest.split('/').next())
        .unwrap()
        .parse()
        .unwrap();
    assert!(abx::forwarder::read_session_metadata(&cache_dir, "close-fail").is_some());
    assert_ne!(port, echo_port);

    // close 不经过 --node，也不注入 state；即使 agent-browser 非 0 退出仍要清理转发器。
    let argv_close = home.path().join("argv-close-fail.txt");
    let close = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv_close)
        .env("FAKE_EXIT", "7")
        .args(["--session", "close-fail", "close"])
        .output()
        .unwrap();
    assert_eq!(close.status.code(), Some(7), "应保留 agent-browser 退出码");
    let args = fs::read_to_string(&argv_close).unwrap();
    assert!(args.lines().any(|arg| arg == "close"), "{args}");
    assert!(!args.contains("--state"), "close 不应注入 cookie state: {args}");
    assert!(!args.contains("--cdp"), "close 不应展开 --cdp: {args}");
    assert!(abx::forwarder::read_session_metadata(&cache_dir, "close-fail").is_none());
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "close 失败后端口也应释放");
}

#[cfg(unix)]
#[test]
fn abw_node_close_stops_forwarder_before_slow_browser_close() {
    let (home, _hub_home, _hub, _node, _echo_port, _hub_addr, _net_lock) = setup_node_chrome_net();
    let cache_dir = home.path().join(".cache/abx");
    let _cleanup = ForwarderCleanupGuard(cache_dir.clone());
    let fake = home.path().join("fake-browser-slow-close.sh");
    write_fake_browser(&fake);

    let argv_open = home.path().join("argv-slow-open.txt");
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv_open)
        .args(["--cdp", "node://hub", "--session", "slow-close", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let port: u16 = read_cdp_value(&argv_open)
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|rest| rest.split('/').next())
        .unwrap()
        .parse()
        .unwrap();

    let argv_close = home.path().join("argv-slow-close.txt");
    let mut child = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", &argv_close)
        .env("FAKE_SLEEP", "1")
        .args(["--session", "slow-close", "close"])
        .spawn()
        .unwrap();
    wait_for(|| argv_close.exists(), Duration::from_secs(2), "慢速 agent-browser close 已启动");
    assert!(abx::forwarder::read_session_metadata(&cache_dir, "slow-close").is_none());
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "不应等浏览器 close 完成才停转发器");
    assert!(child.try_wait().unwrap().is_none(), "测试中 agent-browser close 仍在 sleep");
    assert!(child.wait().unwrap().success(), "慢速 close 最终应成功退出");
}

#[cfg(unix)]
#[test]
fn abw_node_forwarder_stops_when_switching_to_local_target() {
    let (home, _hub_home, _hub, _node, _echo_port, _hub_addr, _net_lock) = setup_node_chrome_net();
    let cache_dir = home.path().join(".cache/abx");
    let _cleanup = ForwarderCleanupGuard(cache_dir.clone());
    let fake = home.path().join("fake-browser-switch.sh");
    write_fake_browser(&fake);

    let argv_node = home.path().join("argv-node.txt");
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv_node)
        .args(["--cdp", "node://hub", "--session", "switch-a", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let port: u16 = read_cdp_value(&argv_node)
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|rest| rest.split('/').next())
        .unwrap()
        .parse()
        .unwrap();
    assert!(abx::forwarder::read_session_metadata(&cache_dir, "switch-a").is_some());

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("ABX_NO_COOKIE_SYNC", "1")
        .args(["--session", "switch-a", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(abx::forwarder::read_session_metadata(&cache_dir, "switch-a").is_none());
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "切回本机目标后旧端口应释放");
}

#[cfg(unix)]
#[test]
fn abw_node_forwarder_exits_when_metadata_is_removed() {
    let (home, _hub_home, _hub, _node, _echo_port, _hub_addr, _net_lock) = setup_node_chrome_net();
    let cache_dir = home.path().join(".cache/abx");
    let _cleanup = ForwarderCleanupGuard(cache_dir.clone());
    let fake = home.path().join("fake-browser-orphan.sh");
    write_fake_browser(&fake);

    let argv = home.path().join("argv-orphan.txt");
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv)
        .args(["--cdp", "node://hub", "--session", "orphan-a", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let port: u16 = read_cdp_value(&argv)
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|rest| rest.split('/').next())
        .unwrap()
        .parse()
        .unwrap();
    let metadata =
        abx::forwarder::read_session_metadata(&cache_dir, "orphan-a").expect("应有元数据");
    fs::remove_file(abx::forwarder::metadata_path(&cache_dir, "orphan-a")).unwrap();
    wait_for(
        || !abx::forwarder::metadata_process_alive(&metadata),
        Duration::from_secs(4),
        "元数据被删除后转发器自清理退出",
    );
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "孤儿转发器端口应释放");
}

#[cfg(unix)]
#[test]
fn abw_node_forwarder_concurrent_same_session_shares_one_process() {
    let (home, _hub_home, _hub, _node, echo_port, _hub_addr, _net_lock) = setup_node_chrome_net();
    let cache_dir = home.path().join(".cache/abx");
    let _cleanup = ForwarderCleanupGuard(cache_dir.clone());
    let fake = home.path().join("fake-browser-concurrent.sh");
    fs::write(
        &fake,
        "#!/bin/sh\nif [ -n \"$FAKE_ARGV_DIR\" ]; then printf '%s\\n' \"$@\" > \"$FAKE_ARGV_DIR/argv.$$\"; fi\nif [ -n \"$FAKE_SLEEP\" ]; then sleep \"$FAKE_SLEEP\"; fi\nexit 0\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let argv_dir = home.path().join("argv-dir");
    fs::create_dir_all(&argv_dir).unwrap();
    let mut children = Vec::new();
    for _ in 0..4 {
        let child = abw(home.path())
            .env("ABX_AGENT_BROWSER", &fake)
            .env("ABX_FORWARD_IDLE_SECS", "30")
            .env("FAKE_ARGV_DIR", &argv_dir)
            .env("FAKE_SLEEP", "1")
            .args(["--cdp", "node://hub", "--session", "race", "open", "https://example.com"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        children.push(child);
    }
    for child in children {
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    }
    let mut files: Vec<_> =
        fs::read_dir(&argv_dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    files.sort();
    assert_eq!(files.len(), 4, "四个并发命令都应执行");
    let first = read_cdp_value(&files[0]);
    assert!(first.starts_with("ws://127.0.0.1:"), "{first}");
    let first_port: u16 = first
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|rest| rest.split('/').next())
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(first_port, echo_port);
    for file in &files[1..] {
        assert_eq!(read_cdp_value(file), first, "并发同 session 命令应得到同一端点");
    }
    let metadata = abx::forwarder::read_session_metadata(&cache_dir, "race").expect("应有元数据");
    assert!(abx::forwarder::metadata_process_alive(&metadata));
    let meta_files = fs::read_dir(abx::forwarder::forwarders_dir(&cache_dir))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.ends_with(".json") && !name.ends_with(".spec.json")
        })
        .count();
    assert_eq!(meta_files, 1, "同 session 并发只应创建一个转发器");
    echo_roundtrip(first_port, b"concurrent-session");
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "端到端 CLI 测试串联 hub 注册、审批、cookie 同步与远程 Chrome 查询"
)]
fn abw_node_end_to_end_roundtrips_through_hub_and_node() {
    let home = tempfile::tempdir().unwrap();
    let hub_home = tempfile::tempdir().unwrap();
    let (echo_port, echo_thread) = start_echo_server();
    let hub_port = free_port();
    let node_port = free_port();
    let hub_addr = format!("127.0.0.1:{hub_port}");
    let node_addr = format!("127.0.0.1:{node_port}");

    let cfg_dir = home.path().join(".config/abx");
    fs::create_dir_all(&cfg_dir).unwrap();
    let root_key = "a".repeat(64);
    let derived_key = abx::tunnel::enroll::derive_hub_node_key(&root_key, "win11");
    let cfg = format!(
        "[remote]\nport = {echo_port}\n\n[node]\nid = \"mac-1\"\nlisten = \"127.0.0.1:0\"\nnetwork_token = \"secret\"\nallowed_ports = [{echo_port}]\nnode_key = \"{root_key}\"\n\n[[node.hubs]]\nname = \"win11\"\naddress = \"{hub_addr}\"\nnetwork_token = \"secret\"\n"
    );
    fs::write(cfg_dir.join("config.toml"), &cfg).unwrap();
    let hub_cfg_dir = hub_home.path().join(".config/abx");
    fs::create_dir_all(&hub_cfg_dir).unwrap();
    fs::write(
        hub_cfg_dir.join("config.toml"),
        format!(
            "[remote]\nport = {echo_port}\n\n[node]\nrole = \"hub\"\nid = \"win11\"\ndescription = \"测试 hub：Chrome 与 cookie sink\"\nlisten = \"{hub_addr}\"\nnetwork_token = \"secret\"\nnode_key = \"{}\"\ncookie_sync = \"off\"\nallowed_ports = [{echo_port}]\n",
            "b".repeat(64)
        ),
    )
    .unwrap();
    let nodes_path = hub_home.path().join(".local/share/abx/hub-nodes.json");
    fs::create_dir_all(nodes_path.parent().unwrap()).unwrap();
    fs::write(
        &nodes_path,
        serde_json::json!({
            "version": 1,
            "nodes": [
                {
                    "node_id": "mac-1",
                    "key_hash": abx::tunnel::enroll::key_hash(&derived_key),
                    "status": "approved",
                    "listen_port": 7940,
                    "last_addr": null,
                    "created_at": 1,
                    "updated_at": 1
                },
                {
                    "node_id": "mac-2",
                    "key_hash": "offline-node-hash",
                    "status": "approved",
                    "listen_port": 7940,
                    "last_addr": null,
                    "created_at": 1,
                    "updated_at": 1
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let hub_chrome_data = hub_home.path().join("chrome-data");
    fs::create_dir_all(&hub_chrome_data).unwrap();
    fs::write(
        hub_chrome_data.join("DevToolsActivePort"),
        format!("{echo_port}\n/devtools/browser/test-uuid\n"),
    )
    .unwrap();
    let mut hub_child = abx(hub_home.path())
        .args(["hub"])
        .env("ABX_CHROME_USER_DATA_DIR", &hub_chrome_data)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_port_open_child(
        hub_addr.parse().unwrap(),
        &mut hub_child,
        Duration::from_secs(10),
        "hub 监听",
    );
    let hub = ChildGuard(hub_child);

    let mut node_child = abx(home.path())
        .args(["node", "--id", "mac-1", "--listen", &node_addr, "--advertise", &node_addr])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_port_open_child(
        node_addr.parse().unwrap(),
        &mut node_child,
        Duration::from_secs(10),
        "node 监听",
    );
    let node = ChildGuard(node_child);
    // node 在监听后立即向 hub 注册；轮询 hub Lookup 直到注册往返完成（避免固定 sleep 的 flaky）。
    wait_for(
        || hub_lookup_online(&hub_addr, "secret", "mac-1"),
        Duration::from_secs(10),
        "node 注册到 hub",
    );

    // abw nodes 查询 hub 上可连接的节点 Chrome（只用 abw 自身的 node_key 派生身份）。
    let out = abw(home.path()).args(["nodes", "--json"]).output().unwrap();
    assert!(
        out.status.success(),
        "code={:?} stdout={} stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], true, "{json}");
    assert!(json["errors"].as_array().unwrap().is_empty(), "{json}");
    let nodes = json["data"]["nodes"].as_array().unwrap();
    // 查询者 mac-1 自身不会出现在可连接列表里；在线的 hub 节点应可见并可访问。
    assert!(nodes.iter().all(|node| node["nodeId"] != "mac-1"), "列表不应包含查询者自身: {json}");
    let hub_node = nodes
        .iter()
        .find(|node| node["nodeId"] == "hub")
        .unwrap_or_else(|| panic!("应包含 hub 节点: {json}"));
    assert_eq!(hub_node["hub"], "win11");
    assert_eq!(hub_node["description"], "测试 hub：Chrome 与 cookie sink", "{hub_node}");
    assert_eq!(hub_node["online"], true, "{hub_node}");
    assert_eq!(hub_node["allowed"], true, "{hub_node}");
    assert_eq!(hub_node["chromePort"], echo_port);
    assert_eq!(hub_node["chromeListening"], true, "{hub_node}");
    assert_eq!(hub_node["chromeWsPath"], "/devtools/browser/test-uuid", "{hub_node}");
    // 默认隐藏离线节点；--all 时显示离线节点及原因。
    assert!(nodes.iter().all(|node| node["nodeId"] != "mac-2"), "默认应隐藏离线节点: {json}");
    let out = abw(home.path()).args(["nodes", "--all", "--json"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let all: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let all_nodes = all["data"]["nodes"].as_array().unwrap();
    let offline = all_nodes
        .iter()
        .find(|node| node["nodeId"] == "mac-2")
        .unwrap_or_else(|| panic!("--all 应包含离线节点 mac-2: {all}"));
    assert_eq!(offline["online"], false, "{offline}");
    assert_eq!(offline["allowed"], false, "{offline}");
    assert!(offline["message"].as_str().is_some_and(|m| !m.is_empty()), "{offline}");
    let out = abw(home.path()).args(["nodes"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("win11") && stdout.contains("hub"), "{stdout}");
    assert!(stdout.contains("测试 hub：Chrome 与 cookie sink"), "{stdout}");
    assert!(!stdout.contains("mac-2"), "默认不应显示离线节点: {stdout}");
    let out = abw(home.path()).args(["nodes", "--hub", "missing"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("未找到 hub `missing`"));
    let out = abw(home.path()).args(["nodes", "extra"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("不接受额外参数"));

    let fake = home.path().join("fake-browser.sh");
    write_fake_browser(&fake);
    let argv_file = home.path().join("argv.txt");
    let abw_child = Command::new(env!("CARGO_BIN_EXE_abw"))
        .args(["--cdp", "node://mac-1", "open", "https://example.com"])
        .env("HOME", home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv_file)
        .env("FAKE_SLEEP", "5")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let abw_guard = ChildGuard(abw_child);

    wait_for(
        || fs::read_to_string(&argv_file).is_ok_and(|text| text.lines().any(|line| line == "open")),
        Duration::from_secs(5),
        "fake browser 写出完整 argv",
    );
    let argv_text = fs::read_to_string(&argv_file).unwrap();
    let argv: Vec<String> = argv_text.lines().map(ToString::to_string).collect();
    let cdp_idx = argv.iter().position(|a| a == "--cdp").expect("应展开 --cdp");
    let local_port: u16 = argv[cdp_idx + 1].parse().unwrap();
    assert_ne!(local_port, echo_port, "应使用本地临时端口而非远端端口");
    assert!(!argv.iter().any(|a| a == "--pin-tab"), "不应自动注入 --pin-tab: {argv:?}");
    assert!(argv.iter().any(|a| a == "open"), "{argv:?}");
    assert_eq!(argv.last().map(String::as_str), Some("https://example.com"), "{argv:?}");

    let mut stream = TcpStream::connect(("127.0.0.1", local_port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    stream.write_all(b"hello-abw-node").unwrap();
    let mut buf = [0_u8; 14];
    stream.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"hello-abw-node");

    // Chrome 144+ 模式：目标节点有 DevToolsActivePort 时，abw --cdp node:// 展开为 ws:// 端点。
    let argv_ws_file = home.path().join("argv-ws.txt");
    let abw_ws_child = Command::new(env!("CARGO_BIN_EXE_abw"))
        .args(["--cdp", "node://hub", "open", "https://example.com"])
        .env("HOME", home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv_ws_file)
        .env("FAKE_SLEEP", "5")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let abw_ws_guard = ChildGuard(abw_ws_child);
    wait_for(
        || {
            fs::read_to_string(&argv_ws_file)
                .is_ok_and(|text| text.lines().any(|line| line == "open"))
        },
        Duration::from_secs(5),
        "fake browser 写出完整 ws argv",
    );
    let argv_ws_text = fs::read_to_string(&argv_ws_file).unwrap();
    let argv_ws: Vec<String> = argv_ws_text.lines().map(ToString::to_string).collect();
    let cdp_idx = argv_ws.iter().position(|a| a == "--cdp").expect("应展开 --cdp");
    let cdp_value = &argv_ws[cdp_idx + 1];
    let rest = cdp_value
        .strip_prefix("ws://127.0.0.1:")
        .unwrap_or_else(|| panic!("应展开 ws 端点: {argv_ws:?}"));
    let (port_text, ws_path) = rest.split_once('/').expect("ws URL 应包含路径");
    assert_eq!(format!("/{ws_path}"), "/devtools/browser/test-uuid", "{argv_ws:?}");
    let ws_local_port: u16 = port_text.parse().unwrap();
    assert_ne!(ws_local_port, echo_port, "应仍使用本地临时端口");
    let mut stream = TcpStream::connect(("127.0.0.1", ws_local_port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    stream.write_all(b"hello-ws-node").unwrap();
    let mut buf = [0_u8; 13];
    stream.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"hello-ws-node");

    // 多 hub 部分失败：JSON ok=false 与退出码 1 口径一致，成功 hub 的数据仍返回。
    let partial_cfg = format!(
        "{cfg}\n[[node.hubs]]\nname = \"missing\"\naddress = \"127.0.0.1:1\"\nnetwork_token = \"\"\n"
    );
    fs::write(cfg_dir.join("config.toml"), partial_cfg).unwrap();
    let partial = abw(home.path()).args(["nodes", "--json"]).output().unwrap();
    assert_eq!(
        partial.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&partial.stderr)
    );
    let partial_json: serde_json::Value = serde_json::from_slice(&partial.stdout).unwrap();
    assert_eq!(partial_json["ok"], false, "{partial_json}");
    assert_eq!(partial_json["errors"].as_array().unwrap().len(), 1, "{partial_json}");
    assert!(!partial_json["data"]["nodes"].as_array().unwrap().is_empty(), "{partial_json}");

    drop(abw_guard);
    drop(abw_ws_guard);
    drop(node);
    drop(hub);
    drop(echo_thread);
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "端到端验证旧 hub 配置自动迁移后，本机直接作为客户端访问 allowlist 节点"
)]
fn hub_auto_migrates_and_acts_as_client_for_nodes_and_connect() {
    use std::os::unix::fs::PermissionsExt;

    let hub_home = tempfile::tempdir().unwrap();
    let node_home = tempfile::tempdir().unwrap();
    let (echo_port, echo_thread) = start_echo_server();
    let hub_port = free_port();
    let node_port = free_port();
    let hub_connect_addr = format!("127.0.0.1:{hub_port}");
    let node_addr = format!("127.0.0.1:{node_port}");
    let hub_listen = format!("0.0.0.0:{hub_port}");

    // 模拟 alpha.12 的旧 hub 配置：只有 id / listen / network_token，无 role、无 node_key。
    let hub_cfg_dir = hub_home.path().join(".config/abx");
    fs::create_dir_all(&hub_cfg_dir).unwrap();
    let hub_cfg_path = hub_cfg_dir.join("config.toml");
    fs::write(
        &hub_cfg_path,
        format!(
            "[remote]\nport = {echo_port}\n\n[node]\nid = \"hub-a\"\nlisten = \"{hub_listen}\"\nnetwork_token = \"hub-secret\"\nallowed_ports = [{echo_port}]\ncookie_sync = \"off\"\n"
        ),
    )
    .unwrap();

    // 目标节点 mac 是普通 allowlist 节点，peer 是 hub 自身：node_id = "hub"、hub = "hub-a"。
    let node_cfg_dir = node_home.path().join(".config/abx");
    fs::create_dir_all(&node_cfg_dir).unwrap();
    let node_root_key = "b".repeat(64);
    let node_derived_key = abx::tunnel::enroll::derive_hub_node_key(&node_root_key, "hub-a");
    fs::write(
        node_cfg_dir.join("config.toml"),
        format!(
            "[remote]\nport = {echo_port}\n\n[node]\nrole = \"node\"\nid = \"mac\"\ndescription = \"Mac：Figma 设计稿\"\nlisten = \"127.0.0.1:0\"\nnetwork_token = \"\"\nnode_key = \"{node_root_key}\"\nallowed_ports = [{echo_port}]\ncookie_sync = \"off\"\nchrome_access = \"allowlist\"\n\n[[node.hubs]]\nname = \"hub-a\"\naddress = \"{hub_connect_addr}\"\nnetwork_token = \"hub-secret\"\n\n[[node.peers]]\nname = \"hub-self\"\nhub = \"hub-a\"\nnode_id = \"hub\"\nenabled = true\nsend_cookie = false\nallow_chrome = true\n"
        ),
    )
    .unwrap();

    let nodes_path = hub_home.path().join(".local/share/abx/hub-nodes.json");
    fs::create_dir_all(nodes_path.parent().unwrap()).unwrap();
    fs::write(
        &nodes_path,
        serde_json::json!({
            "version": 1,
            "nodes": [{
                "node_id": "mac",
                "key_hash": abx::tunnel::enroll::key_hash(&node_derived_key),
                "status": "approved",
                "listen_port": node_port,
                "last_addr": null,
                "created_at": 1,
                "updated_at": 1
            }]
        })
        .to_string(),
    )
    .unwrap();

    let hub = ChildGuard(
        abx(hub_home.path())
            .args(["hub"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_port_open(hub_connect_addr.parse().unwrap(), Duration::from_secs(3), "hub 监听");

    // hub 启动已原子补齐 role/node_key，保留 token、id、listen 与审批注册表。
    let migrated = fs::read_to_string(&hub_cfg_path).unwrap();
    let parsed = abx_core::config::Config::parse(&migrated).unwrap();
    assert_eq!(parsed.node.role, Some(abx_core::config::NodeRole::Hub));
    assert_eq!(parsed.node.id.as_deref(), Some("hub-a"));
    assert_eq!(parsed.node.network_token, "hub-secret");
    assert_eq!(parsed.node.listen, hub_listen);
    let hub_key = parsed.node.node_key.clone().expect("迁移应生成 hub node_key");
    assert_eq!(hub_key.len(), 64);
    assert_eq!(fs::metadata(&hub_cfg_path).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(nodes_path.exists());

    let node = ChildGuard(
        abx(node_home.path())
            .args(["node", "--id", "mac", "--listen", &node_addr, "--advertise", &node_addr])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_port_open(node_addr.parse().unwrap(), Duration::from_secs(10), "node 监听");
    wait_for(
        || {
            let out = abw(hub_home.path()).args(["nodes", "--all", "--json"]).output();
            out.is_ok_and(|out| {
                out.status.success()
                    && serde_json::from_slice::<serde_json::Value>(&out.stdout).is_ok_and(|json| {
                        json["data"]["nodes"].as_array().is_some_and(|nodes| {
                            nodes.iter().any(|node| {
                                node["nodeId"] == "mac"
                                    && node["online"] == true
                                    && node["allowed"] == true
                            })
                        })
                    })
            })
        },
        Duration::from_secs(6),
        "mac 在 hub 的节点列表中上线",
    );

    // 1) hub 本机直接运行 abw nodes：使用 self-uplink + source_node=hub 派生身份。
    let out = abw(hub_home.path()).args(["nodes", "--json"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], true, "{json}");
    assert!(json["errors"].as_array().unwrap().is_empty(), "{json}");
    let mac = json["data"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["nodeId"] == "mac")
        .unwrap_or_else(|| panic!("hub 客户端应看到 mac: {json}"));
    assert_eq!(mac["hub"], "hub-a");
    assert_eq!(mac["description"], "Mac：Figma 设计稿", "{mac}");
    assert_eq!(mac["online"], true, "{mac}");
    assert_eq!(mac["allowed"], true, "{mac}");
    assert_eq!(mac["chromePort"], echo_port, "{mac}");
    assert_eq!(mac["chromeListening"], true, "{mac}");

    let out = abx(hub_home.path()).args(["node", "hub", "list", "--json"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let hubs_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(hubs_json["data"]["role"], "hub", "{hubs_json}");
    let hubs = hubs_json["data"]["hubs"].as_array().unwrap();
    assert_eq!(hubs.len(), 1, "{hubs_json}");
    assert_eq!(hubs[0]["name"], "hub-a");
    assert_eq!(hubs[0]["address"], hub_connect_addr);
    assert_eq!(hubs[0]["self"], true);

    // 2) hub 本机运行 abw --cdp node://mac：转发授权到目标 allowlist 节点并访问其 Chrome 端口。
    let fake = hub_home.path().join("fake-browser.sh");
    write_fake_browser(&fake);
    let argv_file = hub_home.path().join("argv.txt");
    let abw_child = Command::new(env!("CARGO_BIN_EXE_abw"))
        .args(["--cdp", "node://mac", "open", "https://example.com"])
        .env("HOME", hub_home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_FORWARD_IDLE_SECS", "30")
        .env("FAKE_ARGV", &argv_file)
        .env("FAKE_SLEEP", "5")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let abw_guard = ChildGuard(abw_child);
    wait_for(
        || fs::read_to_string(&argv_file).is_ok_and(|text| text.lines().any(|line| line == "open")),
        Duration::from_secs(6),
        "fake browser 写出完整 argv",
    );
    let argv_text = fs::read_to_string(&argv_file).unwrap();
    let argv: Vec<String> = argv_text.lines().map(ToString::to_string).collect();
    let cdp_idx = argv.iter().position(|a| a == "--cdp").expect("应展开 --cdp");
    let cdp_port: u16 = argv[cdp_idx + 1].parse().unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", cdp_port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    stream.write_all(b"hello-hub-node").unwrap();
    let mut buf = [0_u8; 14];
    stream.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"hello-hub-node");
    drop(stream);
    drop(abw_guard);

    // 3) hub 本机运行 abx connect --node mac：同样通过统一 NodeClient 走 allowlist grant。
    let local_port = free_port();
    let local_addr = format!("127.0.0.1:{local_port}");
    let connect_child = ChildGuard(
        abx(hub_home.path())
            .args([
                "connect",
                "--node",
                "mac",
                "--remote",
                &echo_port.to_string(),
                "--local",
                &local_addr,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_port_open(local_addr.parse().unwrap(), Duration::from_secs(5), "abx connect 本地监听");
    echo_roundtrip(local_port, b"hub-connect");
    drop(connect_child);

    // 客户端命令不会改写已迁移的 hub 配置（幂等）。
    let after = fs::read_to_string(&hub_cfg_path).unwrap();
    let after_cfg = abx_core::config::Config::parse(&after).unwrap();
    assert_eq!(after_cfg.node.node_key.as_deref(), Some(hub_key.as_str()));
    assert_eq!(after_cfg.node.network_token, "hub-secret");

    drop(node);
    drop(hub);
    drop(echo_thread);
}

#[cfg(unix)]
#[test]
fn abw_query_and_node_require_config_with_exit_code_two() {
    let home = tempfile::tempdir().unwrap();
    let no_hub = abw(home.path()).args(["nodes", "--json"]).output().unwrap();
    assert_eq!(no_hub.status.code(), Some(2));
    let envelope: serde_json::Value = serde_json::from_slice(&no_hub.stdout)
        .expect("--json 失败时也必须输出 envelope，脚本不能只拿到空 stdout");
    assert_eq!(envelope["ok"], false, "{envelope}");
    assert!(envelope["errors"][0]["error"].is_string(), "{envelope}");
    let cfg_dir = home.path().join(".config/abx");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.toml"),
        "[remote]\nport = 9222\n\n[node]\nid = \"mac-1\"\n\n[[node.hubs]]\nname = \"win11\"\naddress = \"127.0.0.1:7940\"\nnetwork_token = \"secret\"\n",
    )
    .unwrap();
    let missing_key = abw(home.path()).args(["nodes", "--json"]).output().unwrap();
    assert_eq!(missing_key.status.code(), Some(2));
    let envelope: serde_json::Value = serde_json::from_slice(&missing_key.stdout).unwrap();
    assert_eq!(envelope["ok"], false, "{envelope}");
    assert!(
        envelope["errors"][0]["error"].as_str().unwrap_or_default().contains("node_key"),
        "{envelope}"
    );
    let node_missing_key = abw_with_fake_browser(home.path())
        .args(["--cdp", "node://win11/leaf", "open", "https://example.com"])
        .output()
        .unwrap();
    assert_eq!(node_missing_key.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&node_missing_key.stderr).contains("node_key"));
}

#[test]
fn hub_cli_lists_and_approves_registered_nodes() {
    let home = tempfile::tempdir().unwrap();
    let nodes_path = home.path().join(".local/share/abx/hub-nodes.json");
    fs::create_dir_all(nodes_path.parent().unwrap()).unwrap();
    fs::write(
        &nodes_path,
        serde_json::json!({
            "version": 1,
            "nodes": [{
                "node_id": "mac-1",
                "key_hash": "abc",
                "status": "pending",
                "listen_port": 7940,
                "last_addr": "10.0.0.8:7940",
                "created_at": 1,
                "updated_at": 1
            }]
        })
        .to_string(),
    )
    .unwrap();

    let pending = abx(home.path()).args(["hub", "pending"]).output().unwrap();
    assert!(pending.status.success(), "{}", String::from_utf8_lossy(&pending.stderr));
    let text = String::from_utf8_lossy(&pending.stdout);
    assert!(text.contains("mac-1") && text.contains("10.0.0.8:7940"), "{text}");

    let approve = abx(home.path()).args(["hub", "approve", "mac-1"]).output().unwrap();
    assert!(approve.status.success(), "{}", String::from_utf8_lossy(&approve.stderr));
    let nodes = abx(home.path()).args(["hub", "nodes"]).output().unwrap();
    let text = String::from_utf8_lossy(&nodes.stdout);
    assert!(text.contains("mac-1") && text.contains("approved"), "{text}");

    let revoke = abx(home.path()).args(["hub", "revoke", "mac-1"]).output().unwrap();
    assert!(revoke.status.success(), "{}", String::from_utf8_lossy(&revoke.stderr));
    let nodes = abx(home.path()).args(["hub", "nodes"]).output().unwrap();
    let text = String::from_utf8_lossy(&nodes.stdout);
    assert!(text.contains("revoked"), "{text}");
}

#[cfg(unix)]
#[test]
fn abx_node_hub_list_migrates_legacy_hub_config() {
    let home = tempfile::tempdir().unwrap();
    let cfg_dir = home.path().join(".config/abx");
    fs::create_dir_all(&cfg_dir).unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    fs::write(
        &cfg_path,
        "[node]\nid = \"hub-list\"\nlisten = \"127.0.0.1:7940\"\nnetwork_token = \"hub-secret\"\n",
    )
    .unwrap();
    let out = abx(home.path()).args(["node", "hub", "list"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("hub-list"), "list 应展示 self-uplink: {stdout}");
    let text = fs::read_to_string(&cfg_path).unwrap();
    assert!(text.contains("role = \"hub\""), "旧 hub 配置应完成迁移: {text}");
    assert!(text.contains("node_key"), "迁移应补齐 node_key: {text}");
}

#[cfg(unix)]
#[test]
fn abw_nodes_rejects_concrete_non_loopback_hub_listen() {
    let home = tempfile::tempdir().unwrap();
    let cfg_dir = home.path().join(".config/abx");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.toml"),
        format!(
            "[node]\nrole = \"hub\"\nid = \"hub-x\"\nlisten = \"203.0.113.10:7940\"\nnetwork_token = \"t\"\nnode_key = \"{}\"\n",
            "d".repeat(64)
        ),
    )
    .unwrap();
    let out = abw(home.path()).args(["nodes", "--json"]).output().unwrap();
    assert!(!out.status.success(), "非回环 listen 应失败");
    let combined =
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(
        combined.contains("非回环") || combined.contains("回环"),
        "输出应提示非回环监听: {combined}"
    );
}

#[cfg(unix)]
#[test]
fn abw_state_node_plain_command_keeps_ownership_when_active() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "abc", 1)]);
    mark_default_source(home.path(), "mac-1");

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state", "node:mac-1", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    // 活跃 session 上执行普通命令：不得清掉 cookieSync / cookieSource。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_ACTIVE_SESSION", "s1")
        .args(["--session", "s1", "snapshot"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["cookieSync"], true, "{registry}");
    assert_eq!(registry["sessions"]["s1"]["cookieSource"], "mac-1", "{registry}");
    assert_eq!(read_argv(home.path()), vec!["--session", "s1", "snapshot"]);
}

#[cfg(unix)]
#[test]
fn abw_no_cookie_sync_is_reversible_on_active_session() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "abc", 1)]);
    mark_default_source(home.path(), "mac-1");

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state", "node:mac-1", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_ACTIVE_SESSION", "s1")
        .args(["--no-cookie-sync", "--session", "s1", "snapshot"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["cookieSync"], false, "{registry}");
    assert_eq!(registry["sessions"]["s1"]["cookieSource"], "mac-1", "关闭同步不应丢失来源");

    // 同一 session 再用 --state 必须恢复同步（而不是永久 disabled）。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_ACTIVE_SESSION", "s1")
        .args(["--state", "node:mac-1", "--session", "s1", "snapshot"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["cookieSync"], true, "{registry}");
    assert_eq!(registry["sessions"]["s1"]["cookieSource"], "mac-1");
    // 已活跃 session 不重复注入 --state（避免重置页面）。
    assert_eq!(read_argv(home.path()), vec!["--session", "s1", "snapshot"]);
}

#[cfg(unix)]
#[test]
fn abw_state_node_rejects_switching_source_on_active_session() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "a", 1)]);
    create_source_sidecar(home.path(), "mac-2", &[(".example.com", "sid", "b", 1)]);
    mark_default_source(home.path(), "mac-1");

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state", "node:mac-1", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_ACTIVE_SESSION", "s1")
        .args(["--state", "node:mac-2", "--session", "s1", "snapshot"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("不能切换为 node:mac-2"), "{stderr}");
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["cookieSource"], "mac-1", "{registry}");
}

#[cfg(unix)]
#[test]
fn abw_state_node_rejects_unknown_source_on_active_session() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "abc", 1)]);
    mark_default_source(home.path(), "mac-1");

    // 外部目标建立的活跃 session：注册表没有 cookieSource，不能把它“认领”为 mac-1。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--cdp", "9222", "--session", "s9", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_ACTIVE_SESSION", "s9")
        .args(["--state", "node:mac-1", "--session", "s9", "snapshot"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("未记录其 Cookie 来源"), "{stderr}");
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s9"]["kind"], "external", "{registry}");
    assert_eq!(registry["sessions"]["s9"]["cookieSync"], false, "{registry}");
    assert!(registry["sessions"]["s9"].get("cookieSource").is_none(), "{registry}");

    // 完全没有注册记录的活跃 session（旧版本 / 普通命令启动）同样拒绝。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--session", "su", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_ACTIVE_SESSION", "su")
        .args(["--state", "node:mac-1", "--session", "su", "snapshot"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("未记录其 Cookie 来源"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let registry = read_registry(home.path());
    assert!(registry["sessions"].get("su").is_none(), "{registry}");
}

#[cfg(unix)]
#[test]
fn abw_no_cookie_sync_keeps_external_kind_when_active() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--cdp", "9222", "--session", "s8", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_ACTIVE_SESSION", "s8")
        .args(["--no-cookie-sync", "--session", "s8", "snapshot"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s8"]["kind"], "external", "{registry}");
    assert_eq!(registry["sessions"]["s8"]["cookieSync"], false, "{registry}");
}

#[cfg(unix)]
#[test]
fn abw_active_profile_session_rejects_switching_to_external_target() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "abc", 1)]);
    mark_default_source(home.path(), "mac-1");

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--profile", "node:mac-1", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    // 活跃 session 仍占用托管 profile：不允许直接切到外部目标，否则 profile 占用
    // 记录会被提前清空，别的 session 可能并发启动同一 user-data-dir。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .env("FAKE_ACTIVE_SESSION", "s1")
        .args(["--cdp", "9222", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("不能直接切换浏览器目标"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["kind"], "managed", "{registry}");
    assert_eq!(registry["sessions"]["s1"]["cookieSync"], true, "{registry}");
    assert_eq!(registry["sessions"]["s1"]["profile"], "node:mac-1", "{registry}");
    assert_eq!(registry["sessions"]["s1"]["cookieSource"], "mac-1", "{registry}");
}

#[cfg(unix)]
#[test]
fn abw_state_node_without_session_registers_default() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "abc", 1)]);
    mark_default_source(home.path(), "mac-1");

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state", "node:mac-1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["default"]["cookieSync"], true, "{registry}");
    assert_eq!(registry["sessions"]["default"]["cookieSource"], "mac-1", "{registry}");
}

#[cfg(unix)]
#[test]
fn abw_native_profile_and_external_target_detach_ownership() {
    let home = tempfile::tempdir().unwrap();
    write_node_config(home.path(), "sink");
    let fake = home.path().join("fake-agent-browser");
    write_recording_fake_browser(&fake);
    create_source_sidecar(home.path(), "mac-1", &[(".example.com", "sid", "abc", 1)]);
    mark_default_source(home.path(), "mac-1");

    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state", "node:mac-1", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));

    // 原生 --profile：同一 session 改用本机 profile 后不再由 abw 托管 Cookie。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--profile", "Default", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["cookieSync"], false, "{registry}");
    assert!(registry["sessions"]["s1"].get("cookieSource").is_none(), "{registry}");

    // 外部目标：kind=external，同样清空来源。
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--state", "node:mac-1", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--cdp", "9222", "--session", "s1", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s1"]["kind"], "external", "{registry}");
    assert_eq!(registry["sessions"]["s1"]["cookieSync"], false, "{registry}");
    assert!(registry["sessions"]["s1"].get("cookieSource").is_none(), "{registry}");
}

#[cfg(unix)]
#[test]
fn abw_cookie_sources_reports_unreadable_directory() {
    let home = tempfile::tempdir().unwrap();
    let sources = home.path().join(".agentcookie/sources");
    fs::create_dir_all(sources.parent().unwrap()).unwrap();
    // 用普通文件占位：read_dir 会返回 NotADirectory，而不是“没有 source”。
    fs::write(&sources, "not a directory").unwrap();

    let out = abw(home.path()).args(["cookie-sources", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["ok"], false, "{envelope}");
    assert!(
        envelope["errors"][0]["error"]
            .as_str()
            .unwrap_or_default()
            .contains("读取 cookie source 目录"),
        "{envelope}"
    );

    let out = abw(home.path()).args(["cookie-sources"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("读取 cookie source 目录"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
#[test]
fn abw_without_args_prints_short_usage_to_stderr() {
    let home = tempfile::tempdir().unwrap();
    let out = abw(home.path()).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty(), "stdout: {}", String::from_utf8_lossy(&out.stdout));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("运行 `abw --help` 查看完整帮助"), "{stderr}");
    assert!(!stderr.contains("Cookie 来源（二选一"), "无参数不应打印整页帮助: {stderr}");
}
