//! CLI 行为测试：`--help` / `--version` 契约、`abx sync` 与 `abx relay` 的端到端行为。

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use rusqlite::Connection;

/// 构造隔离环境的 `abx` 命令：HOME 指向临时目录，并清掉可能继承的 `ABX_*` 变量。
fn abx(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_abx"));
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
        "ABX_RELAY_LISTEN",
        "ABX_RELAY_TARGET",
        "ABX_REMOTE_HOST",
        "ABX_REMOTE_PORT",
        "ABX_WATCH_INTERVAL_MS",
    ] {
        cmd.env_remove(key);
    }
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
        "watch",
        "inject",
        "relay",
        "remote",
        "agentcookie",
        "skill",
        "doctor",
        "status",
    ] {
        assert!(stdout.contains(sub), "help 缺少子命令 {sub}: {stdout}");
    }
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
    assert!(stdout.contains("--no-cookie-sync"));
    assert!(stdout.contains("--remote"));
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

#[test]
fn relay_rejects_invalid_address_with_usage_exit_code() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).args(["relay", "--listen", "not-an-address"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("无效"), "{stderr}");
}

#[expect(clippy::unwrap_used, reason = "测试辅助函数：分配端口失败即 panic")]
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

fn wait_for_connect(addr: &str) -> TcpStream {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match TcpStream::connect(addr) {
            Ok(stream) => return stream,
            Err(err) if Instant::now() < deadline => {
                let _ = err;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => panic!("无法连接 {addr}: {err}"),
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

#[test]
fn relay_forwards_tcp_through_cli() {
    let home = tempfile::tempdir().unwrap();
    // 本地 echo server
    let echo_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let echo_addr = echo_listener.local_addr().unwrap();
    let echo_thread = std::thread::spawn(move || {
        if let Ok((mut socket, _)) = echo_listener.accept() {
            let mut buf = [0u8; 64];
            if let Ok(n) = socket.read(&mut buf) {
                let _ = socket.write_all(&buf[..n]);
            }
        }
    });

    let listen_port = free_port();
    let listen_addr = format!("127.0.0.1:{listen_port}");
    let child = abx(home.path())
        .args(["relay", "--listen", &listen_addr, "--target", &echo_addr.to_string()])
        .spawn()
        .unwrap();
    let _guard = ChildGuard(child);

    let mut client = wait_for_connect(&listen_addr);
    client.write_all(b"ping").unwrap();
    let mut buf = [0u8; 4];
    client.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"ping");
    echo_thread.join().unwrap();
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
        "ABX_RELAY_LISTEN",
        "ABX_RELAY_TARGET",
        "ABX_REMOTE_HOST",
        "ABX_REMOTE_PORT",
        "ABX_WATCH_INTERVAL_MS",
        "AGENT_BROWSER_SESSION",
        "AGENT_BROWSER_STATE",
        "ABX_NO_COOKIE_SYNC",
        "FAKE_ARGV",
        "FAKE_EXIT",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备/读取数据失败即 panic")]
fn write_fake_browser(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    fs::write(
        path,
        "#!/bin/sh\nif [ -n \"$FAKE_ARGV\" ]; then printf '%s\\n' \"$@\" > \"$FAKE_ARGV\"; fi\nexit \"${FAKE_EXIT:-0}\"\n",
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[expect(clippy::unwrap_used, reason = "测试辅助函数：准备/读取数据失败即 panic")]
fn read_argv(home: &Path) -> Vec<String> {
    let path = home.join("argv.txt");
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
fn abw_default_injects_state_and_registers_managed() {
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
        .args(["--session", "s1", "open", "https://example.com"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let state_path = home.path().join(".cache/abx/state.json");
    assert!(state_path.exists(), "默认应刷新 state");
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
fn abw_remote_and_cdp_are_external_without_state() {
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
        .args(["--remote", "--session", "s4", "open", "https://x"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        read_argv(home.path()),
        vec!["--cdp", "9222", "--pin-tab", "--session", "s4", "open", "https://x"]
    );
    assert!(!home.path().join(".cache/abx/state.json").exists());
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s4"]["cookieSync"], false);
    assert_eq!(registry["sessions"]["s4"]["kind"], "external");

    // ABX_REMOTE_PORT 覆盖默认端口
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("ABX_REMOTE_PORT", "9333")
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--remote", "--session", "s5", "open"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(read_argv(home.path())[0..3], ["--cdp", "9333", "--pin-tab"]);

    // 显式 --cdp：原样透传、external
    let out = abw(home.path())
        .env("ABX_AGENT_BROWSER", &fake)
        .env("FAKE_ARGV", home.path().join("argv.txt"))
        .args(["--session", "s6", "--cdp", "9222", "open"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(read_argv(home.path()), vec!["--session", "s6", "--cdp", "9222", "open"]);
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["s6"]["kind"], "external");
}

#[cfg(unix)]
#[test]
fn abw_passthrough_exit_code_and_registry_env_session() {
    let home = tempfile::tempdir().unwrap();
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
    let registry = read_registry(home.path());
    assert_eq!(registry["sessions"]["env-session"]["cookieSync"], true);
    assert_eq!(registry["sessions"]["env-session"]["kind"], "managed");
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

#[test]
fn init_dry_run_plans_without_writing_files() {
    let home = tempfile::tempdir().unwrap();
    let out = abx(home.path()).args(["init", "--as", "sink", "--dry-run"]).output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[dry-run]"), "{stdout}");
    assert!(stdout.contains("systemctl --user daemon-reload"), "{stdout}");
    assert!(!home.path().join(".config/abx/config.toml").exists());
    assert!(!home.path().join(".config/agentcookie/sink.yaml").exists());
    assert!(!home.path().join(".config/systemd/user").exists());
}

#[test]
fn init_sink_then_uninstall_roundtrip_with_local_agentcookie() {
    let home = tempfile::tempdir().unwrap();
    let fake_agentcookie = home.path().join("agentcookie-bin");
    fs::write(&fake_agentcookie, "#!/bin/sh\nexit 0\n").unwrap();
    let out = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["init", "--as", "sink"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let config_text = fs::read_to_string(home.path().join(".config/abx/config.toml")).unwrap();
    assert!(config_text.contains("# managed by abx"));
    let sink_yaml = fs::read_to_string(home.path().join(".config/agentcookie/sink.yaml")).unwrap();
    assert!(sink_yaml.contains("live_cdp:"));
    assert!(sink_yaml.contains("skip_chrome_sqlite: true"));
    for unit in ["agentcookie-sink.service", "abx-relay.service", "abx-watch.service"] {
        let path = home.path().join(".config/systemd/user").join(unit);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# managed by abx"), "{unit}");
    }

    // 再次 init：幂等，不生成 sink.yaml 备份
    let second = abx(home.path())
        .env("ABX_AGENTCOOKIE", &fake_agentcookie)
        .args(["init", "--as", "sink"])
        .output()
        .unwrap();
    assert!(second.status.success());
    let stdout = String::from_utf8_lossy(&second.stdout);
    assert!(stdout.contains("sink.yaml 已包含所需配置"), "{stdout}");
    let sink_dir_entries: Vec<String> = fs::read_dir(home.path().join(".config/agentcookie"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !sink_dir_entries.iter().any(|n| n.starts_with("sink.yaml.bak.")),
        "{sink_dir_entries:?}"
    );

    // uninstall 清理 abx 生成的文件
    let un = abx(home.path()).arg("uninstall").output().unwrap();
    assert!(un.status.success(), "stderr: {}", String::from_utf8_lossy(&un.stderr));
    assert!(!home.path().join(".config/abx/config.toml").exists());
    assert!(!home.path().join(".config/agentcookie/sink.yaml").exists());
    assert!(!home.path().join(".config/systemd/user/agentcookie-sink.service").exists());
    assert!(!home.path().join(".config/systemd/user/abx-relay.service").exists());
    assert!(!home.path().join(".config/systemd/user/abx-watch.service").exists());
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
