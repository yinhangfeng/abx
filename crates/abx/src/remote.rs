//! `abx remote`：Mac 端反向 ssh 隧道（`up` / `status` / `down`）与远端 sink 初始化（`setup` / `uninstall`）。

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use abx_core::config::{DEFAULT_REMOTE_PORT, RemoteConfig};
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::config::LoadedConfig;
use crate::system::System;

/// 本机调试端口探测超时（毫秒）。
pub const PROBE_TIMEOUT_MS: u64 = 1500;
/// 看护循环中 ssh 退出后的重连间隔（毫秒）。
pub const RECONNECT_DELAY_MS: u64 = 3000;
/// `remote setup` 要求的远端最低 Node.js 主版本。
pub const MIN_NODE_MAJOR: u32 = 22;

/// 解析后的 remote 隧道端点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEndpoint {
    /// SSH 主机。
    pub host: String,
    /// 调试端口（本机与远端相同）。
    pub port: u16,
}

impl RemoteEndpoint {
    /// 合并 CLI 参数与配置得到端点；缺少 host 时报错。
    ///
    /// # Errors
    ///
    /// 未提供 `--host` 且配置/环境变量中也没有 SSH 主机时返回错误。
    pub fn resolve(config: &RemoteConfig, host: Option<String>, port: Option<u16>) -> Result<Self> {
        let host = host
            .filter(|h| !h.trim().is_empty())
            .or_else(|| config.host.clone().filter(|h| !h.trim().is_empty()))
            .ok_or_else(|| {
                anyhow!("缺少 SSH 主机：请传 --host、设置 [remote].host 或设置 ABX_REMOTE_HOST")
            })?;
        let port = port.unwrap_or(if config.port == 0 { DEFAULT_REMOTE_PORT } else { config.port });
        Ok(Self { host: host.trim().to_string(), port })
    }
}

/// pid 文件路径：`<cache_dir>/remote-<port>.pid`。
#[must_use]
pub fn pid_path(cache_dir: &Path, port: u16) -> PathBuf {
    cache_dir.join(format!("remote-{port}.pid"))
}

/// 日志文件路径：`<cache_dir>/remote-<port>.log`。
#[must_use]
pub fn log_path(cache_dir: &Path, port: u16) -> PathBuf {
    cache_dir.join(format!("remote-{port}.log"))
}

/// pid 文件内容（JSON，一行）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PidRecord {
    /// 看护进程 pid（也是进程组 id）。
    pub pid: u32,
    /// 远端 SSH 主机。
    #[serde(default)]
    pub host: String,
}

/// remote 隧道状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteStatus {
    /// pid（pid 文件存在时）。
    pub pid: Option<u32>,
    /// 进程是否存活。
    pub running: bool,
    /// 远端 SSH 主机（来自 pid 文件或配置提示）。
    pub host: Option<String>,
    /// 隧道端口。
    pub port: u16,
    /// 日志文件路径。
    pub log_path: PathBuf,
    /// pid 文件路径。
    pub pid_path: PathBuf,
}

/// 解析 pid 文件内容（支持 JSON 行与纯数字）。
#[must_use]
pub fn parse_pid_record(text: &str) -> Option<PidRecord> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        return serde_json::from_str::<PidRecord>(trimmed).ok();
    }
    let pid = trimmed.parse::<u32>().ok()?;
    Some(PidRecord { pid, host: String::new() })
}

/// 纯函数：根据 pid 文件内容与存活判定构造状态。
#[must_use]
pub fn status_from_text(
    text: Option<&str>,
    port: u16,
    cache_dir: &Path,
    host_hint: Option<&str>,
    alive: &dyn Fn(u32) -> bool,
) -> RemoteStatus {
    let record = text.and_then(parse_pid_record);
    let pid = record.as_ref().map(|r| r.pid);
    let running = pid.is_some_and(alive);
    let host = record
        .as_ref()
        .map(|r| r.host.clone())
        .filter(|h| !h.is_empty())
        .or_else(|| host_hint.map(str::to_string));
    RemoteStatus {
        pid,
        running,
        host,
        port,
        log_path: log_path(cache_dir, port),
        pid_path: pid_path(cache_dir, port),
    }
}

/// 进程是否存活（Unix 下用 `kill -0`）。
#[must_use]
pub fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// 探测本机 `127.0.0.1:<port>` 是否可 TCP 连接（超时 1.5s）。
#[must_use]
pub fn probe_local_port(port: u16) -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(PROBE_TIMEOUT_MS)).is_ok()
}

/// 构造 `ssh` 参数（反向转发 `127.0.0.1:<port>`）。
#[must_use]
pub fn ssh_args(host: &str, port: u16) -> Vec<String> {
    vec![
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "ExitOnForwardFailure=yes".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=15".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=3".to_string(),
        "-N".to_string(),
        "-R".to_string(),
        format!("127.0.0.1:{port}:127.0.0.1:{port}"),
        host.to_string(),
    ]
}

fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// 构造看护循环脚本：ssh 退出 3 秒后重连。
#[must_use]
pub fn watch_loop_script(host: &str, port: u16) -> String {
    let args = ssh_args(host, port).iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ");
    format!("while true; do ssh {args}; sleep {}; done", RECONNECT_DELAY_MS / 1000)
}

/// 启动看护进程所需参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    /// 远端 SSH 主机。
    pub ssh_host: String,
    /// 隧道端口。
    pub port: u16,
    /// 日志文件路径。
    pub log_path: PathBuf,
}

/// 后台进程启动器（测试可注入 mock）。
pub trait RemoteSpawner {
    /// 启动看护进程并返回 pid。
    ///
    /// # Errors
    ///
    /// 无法创建日志或启动进程时返回错误。
    fn spawn(&self, spec: &SpawnSpec) -> Result<u32>;
}

/// 真实启动器：`setsid sh -c <看护脚本>`，stdout/stderr 追加到日志（0600）。
#[derive(Debug, Clone, Copy, Default)]
pub struct RealSpawner;

impl RemoteSpawner for RealSpawner {
    fn spawn(&self, spec: &SpawnSpec) -> Result<u32> {
        let parent = spec
            .log_path
            .parent()
            .ok_or_else(|| anyhow!("日志路径没有父目录: {}", spec.log_path.display()))?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建目录失败: {}", parent.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let log_file = options
            .open(&spec.log_path)
            .with_context(|| format!("打开日志文件失败: {}", spec.log_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                std::fs::set_permissions(&spec.log_path, std::fs::Permissions::from_mode(0o600));
        }
        let log_err = log_file
            .try_clone()
            .with_context(|| format!("复制日志句柄失败: {}", spec.log_path.display()))?;
        let script = watch_loop_script(&spec.ssh_host, spec.port);
        #[cfg(target_os = "macos")]
        let mut command = {
            // macOS 没有 util-linux 的 setsid；用系统自带 perl 调 POSIX::setsid() 建立独立进程组。
            let mut cmd = Command::new("perl");
            cmd.args(["-MPOSIX", "-e", "POSIX::setsid(); exec @ARGV", "--", "/bin/sh", "-c"])
                .arg(&script);
            cmd
        };
        #[cfg(not(target_os = "macos"))]
        let mut command = {
            let mut cmd = Command::new("setsid");
            cmd.arg("sh").arg("-c").arg(&script);
            cmd
        };
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err))
            .spawn()
            .context("启动独立会话的看护进程失败")?;
        Ok(child.id())
    }
}

/// `abx remote up` 的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpOutcome {
    /// 是否已经在运行（未重复启动）。
    pub already_running: bool,
    /// 当前状态。
    pub status: RemoteStatus,
}

fn read_status(
    loaded: &LoadedConfig,
    host_hint: Option<&str>,
    port: u16,
    sys: &dyn System,
    alive: &dyn Fn(u32) -> bool,
) -> Result<RemoteStatus> {
    let path = pid_path(&loaded.paths.cache_dir, port);
    let text = sys.read_to_string(&path)?;
    Ok(status_from_text(text.as_deref(), port, &loaded.paths.cache_dir, host_hint, alive))
}

/// 查询隧道状态。
///
/// # Errors
///
/// 读取 pid 文件失败时返回错误。
pub fn status(
    loaded: &LoadedConfig,
    host: Option<String>,
    port: Option<u16>,
    sys: &dyn System,
) -> Result<RemoteStatus> {
    let endpoint = resolve_endpoint(loaded, host, port)?;
    read_status(loaded, Some(&endpoint.host), endpoint.port, sys, &process_alive)
}

fn resolve_endpoint(
    loaded: &LoadedConfig,
    host: Option<String>,
    port: Option<u16>,
) -> Result<RemoteEndpoint> {
    RemoteEndpoint::resolve(&loaded.config.remote, host, port)
}

/// 启动隧道：先在运行则返回已有 pid；探测端口失败则报错且不 spawn。
///
/// # Errors
///
/// 缺少主机、读写 pid 文件失败或本机调试端口不可连时返回错误。
pub fn up(
    loaded: &LoadedConfig,
    host: Option<String>,
    port: Option<u16>,
    probe: &dyn Fn(u16) -> bool,
    spawner: &dyn RemoteSpawner,
    sys: &dyn System,
) -> Result<UpOutcome> {
    let endpoint = resolve_endpoint(loaded, host, port)?;
    let cache_dir = &loaded.paths.cache_dir;
    let pid_file = pid_path(cache_dir, endpoint.port);
    let existing_text = sys.read_to_string(&pid_file)?;
    let existing = status_from_text(
        existing_text.as_deref(),
        endpoint.port,
        cache_dir,
        Some(&endpoint.host),
        &process_alive,
    );
    if existing.running {
        return Ok(UpOutcome { already_running: true, status: existing });
    }
    if !probe(endpoint.port) {
        return Err(anyhow!(
            "本机 127.0.0.1:{} 不可连：请在 Chrome 打开 chrome://inspect/#remote-debugging 并开启「Allow remote debugging」后重试",
            endpoint.port
        ));
    }
    let spec = SpawnSpec {
        ssh_host: endpoint.host.clone(),
        port: endpoint.port,
        log_path: log_path(cache_dir, endpoint.port),
    };
    let pid = spawner.spawn(&spec)?;
    let record = PidRecord { pid, host: endpoint.host.clone() };
    let content =
        serde_json::to_string(&record).map_err(|e| anyhow!("序列化 pid 记录失败: {e}"))?;
    sys.write_file(&pid_file, &format!("{content}\n"), 0o600)?;
    Ok(UpOutcome {
        already_running: false,
        status: RemoteStatus {
            pid: Some(pid),
            running: true,
            host: Some(endpoint.host),
            port: endpoint.port,
            log_path: spec.log_path,
            pid_path: pid_file,
        },
    })
}

/// 进程控制接口（测试可注入）。
pub trait ProcessControl {
    /// 进程是否存活。
    fn alive(&self, pid: u32) -> bool;
    /// 向进程组发送 SIGTERM；失败时回退到单进程。
    ///
    /// # Errors
    ///
    /// 无法执行 `kill` 时返回错误。
    fn terminate_group(&self, pid: u32) -> Result<()>;
    /// 向进程组发送 SIGKILL。
    ///
    /// # Errors
    ///
    /// 无法执行 `kill` 时返回错误。
    fn kill_group(&self, pid: u32) -> Result<()>;
}

/// 真实进程控制（通过系统 `kill` 命令）。
#[derive(Debug, Clone, Copy, Default)]
pub struct RealProcessControl;

fn send_signal(signal: &str, pid: u32) -> Result<()> {
    let group = format!("-{pid}");
    let output = Command::new("kill")
        .args([signal, &group])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("执行 kill 失败")?;
    if output.success() {
        return Ok(());
    }
    let single = Command::new("kill")
        .args([signal, &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("执行 kill 失败")?;
    if single.success() {
        return Ok(());
    }
    Err(anyhow!("kill {signal} {pid} 失败（进程可能已退出）"))
}

impl ProcessControl for RealProcessControl {
    fn alive(&self, pid: u32) -> bool {
        process_alive(pid)
    }

    fn terminate_group(&self, pid: u32) -> Result<()> {
        send_signal("-TERM", pid)
    }

    fn kill_group(&self, pid: u32) -> Result<()> {
        send_signal("-KILL", pid)
    }
}

/// `abx remote down` 的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownOutcome {
    /// 是否实际发送了终止信号。
    pub stopped: bool,
    /// pid 文件中的 pid（若有）。
    pub pid: Option<u32>,
    /// 操作后的状态（running 恒为 false）。
    pub status: RemoteStatus,
}

/// 停止隧道：向进程组发 SIGTERM，必要时 SIGKILL，并删除 pid 文件。
///
/// # Errors
///
/// 读写 pid 文件或发送信号失败时返回错误。
pub fn down_with(
    loaded: &LoadedConfig,
    host: Option<String>,
    port: Option<u16>,
    sys: &dyn System,
    ctrl: &dyn ProcessControl,
) -> Result<DownOutcome> {
    let endpoint = resolve_endpoint(loaded, host, port)?;
    let cache_dir = &loaded.paths.cache_dir;
    let pid_file = pid_path(cache_dir, endpoint.port);
    let text = sys.read_to_string(&pid_file)?;
    let alive = |pid: u32| ctrl.alive(pid);
    let before =
        status_from_text(text.as_deref(), endpoint.port, cache_dir, Some(&endpoint.host), &alive);
    let mut stopped = false;
    if let Some(pid) = before.pid.filter(|_| before.running) {
        ctrl.terminate_group(pid)?;
        stopped = true;
        for _ in 0..20 {
            if !ctrl.alive(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if ctrl.alive(pid) {
            let _ = ctrl.kill_group(pid);
        }
    }
    if text.is_some() {
        sys.remove_file(&pid_file)?;
    }
    let after = status_from_text(None, endpoint.port, cache_dir, Some(&endpoint.host), &alive);
    Ok(DownOutcome { stopped, pid: before.pid, status: after })
}

/// 停止隧道（真实系统）。
///
/// # Errors
///
/// 同 [`down_with`]。
pub fn down(loaded: &LoadedConfig, host: Option<String>, port: Option<u16>) -> Result<DownOutcome> {
    down_with(loaded, host, port, &crate::system::RealSystem, &RealProcessControl)
}

/// 解析 `node --version` 输出的主版本号（如 `v22.3.1` → 22）。
#[must_use]
pub fn parse_node_major(output: &str) -> Option<u32> {
    let first = output.lines().map(str::trim).find(|line| !line.is_empty())?;
    let trimmed = first.strip_prefix('v').unwrap_or(first);
    let major = trimmed.split('.').next()?;
    major.parse::<u32>().ok()
}

/// `remote setup` 远端安装并初始化 sink 的命令（已有 `abx` 时直接初始化，避免重复从 npm 安装）。
#[must_use]
pub fn setup_install_command() -> String {
    "if command -v abx >/dev/null 2>&1; then abx init --as sink; else npm install -g abx-cli && abx init --as sink; fi".to_string()
}

/// `remote setup` 要执行的两条远端命令。
#[must_use]
pub fn setup_remote_commands(host: &str) -> [String; 2] {
    [
        format!("ssh -o BatchMode=yes {host} 'node --version && npm --version'"),
        format!("ssh -o BatchMode=yes {host} '{}'", setup_install_command()),
    ]
}

/// `abx remote setup` 的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupOutcome {
    /// 远端 SSH 主机。
    pub ssh_host: String,
    /// 是否 dry-run。
    pub dry_run: bool,
    /// 执行（或将执行）的远端命令。
    pub commands: Vec<String>,
    /// 检测到的 Node.js 版本（dry-run 时为 `None`）。
    pub node_version: Option<String>,
}

/// 通过 SSH 在远端安装 `abx-cli` 并执行 `abx init --as sink`。
///
/// # Errors
///
/// 远端缺少 Node.js >= 22 / npm，或安装命令失败时返回错误（不会继续执行后续步骤）。
pub fn run_setup(ssh_host: &str, dry_run: bool, sys: &dyn System) -> Result<SetupOutcome> {
    let host = ssh_host.trim();
    if host.is_empty() {
        return Err(anyhow!("ssh_host 不能为空"));
    }
    let commands = setup_remote_commands(host).to_vec();
    if dry_run {
        return Ok(SetupOutcome {
            ssh_host: host.to_string(),
            dry_run: true,
            commands,
            node_version: None,
        });
    }
    let check = sys
        .run("ssh", &["-o", "BatchMode=yes", host, "node --version && npm --version"])
        .with_context(|| format!("执行 ssh 检查远端 `{host}` 失败"))?;
    if !check.success {
        return Err(anyhow!(
            "远端 `{host}` 需要 Node.js >= {MIN_NODE_MAJOR} 与 npm（检测命令失败: {}）",
            check.stderr.trim()
        ));
    }
    let node_version =
        check.stdout.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string);
    let Some(major) = parse_node_major(&check.stdout) else {
        return Err(anyhow!(
            "远端 `{host}` 需要 Node.js >= {MIN_NODE_MAJOR}（无法解析 node --version 输出: {}）",
            check.stdout.trim()
        ));
    };
    if major < MIN_NODE_MAJOR {
        return Err(anyhow!("远端 `{host}` 的 Node.js 主版本为 {major}，需要 >= {MIN_NODE_MAJOR}"));
    }
    let install_command = setup_install_command();
    let install = sys
        .run("ssh", &["-o", "BatchMode=yes", host, &install_command])
        .with_context(|| format!("执行 ssh 安装远端 `{host}` 失败"))?;
    if !install.success {
        return Err(anyhow!(
            "远端 `{host}` 安装 abx-cli / 初始化 sink 失败: {}",
            install.stderr.trim()
        ));
    }
    Ok(SetupOutcome { ssh_host: host.to_string(), dry_run: false, commands, node_version })
}

/// 通过 SSH 在远端执行 `abx uninstall`。
///
/// # Errors
///
/// ssh 执行失败或远端卸载失败时返回错误。
pub fn run_remote_uninstall(ssh_host: &str, sys: &dyn System) -> Result<String> {
    let host = ssh_host.trim();
    if host.is_empty() {
        return Err(anyhow!("ssh_host 不能为空"));
    }
    let out = sys
        .run("ssh", &["-o", "BatchMode=yes", host, "abx uninstall"])
        .with_context(|| format!("执行 ssh 卸载远端 `{host}` 失败"))?;
    if !out.success {
        return Err(anyhow!("远端 `{host}` 卸载失败: {}", out.stderr.trim()));
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::net::TcpListener;

    use abx_core::config::{Config, DomainRules};
    use abx_core::paths::Paths;

    fn loaded(home: &Path) -> LoadedConfig {
        let paths = Paths::resolve(home, |_| None);
        LoadedConfig {
            config: Config::default(),
            paths,
            rules: DomainRules::default(),
            max_cookies: 3000,
        }
    }

    struct FakeSpawner {
        spec: RefCell<Option<SpawnSpec>>,
        calls: std::cell::Cell<usize>,
        pid: u32,
    }

    impl RemoteSpawner for FakeSpawner {
        fn spawn(&self, spec: &SpawnSpec) -> Result<u32> {
            self.calls.set(self.calls.get() + 1);
            *self.spec.borrow_mut() = Some(spec.clone());
            Ok(self.pid)
        }
    }

    struct FakeCtrl {
        alive: std::cell::Cell<bool>,
        terminated: RefCell<Vec<u32>>,
        killed: RefCell<Vec<u32>>,
    }

    impl ProcessControl for FakeCtrl {
        fn alive(&self, _pid: u32) -> bool {
            self.alive.get()
        }
        fn terminate_group(&self, pid: u32) -> Result<()> {
            self.terminated.borrow_mut().push(pid);
            self.alive.set(false);
            Ok(())
        }
        fn kill_group(&self, pid: u32) -> Result<()> {
            self.killed.borrow_mut().push(pid);
            Ok(())
        }
    }

    #[test]
    fn resolve_endpoint_prefers_cli_then_config() {
        let cfg = RemoteConfig { host: Some("n37".into()), port: 9222 };
        let ep = RemoteEndpoint::resolve(&cfg, None, None).unwrap();
        assert_eq!(ep.host, "n37");
        assert_eq!(ep.port, 9222);
        let ep = RemoteEndpoint::resolve(&cfg, Some("other".into()), Some(9333)).unwrap();
        assert_eq!(ep.host, "other");
        assert_eq!(ep.port, 9333);
        let empty = RemoteConfig { host: None, port: 0 };
        assert!(RemoteEndpoint::resolve(&empty, None, None).is_err());
        let ep = RemoteEndpoint::resolve(&empty, Some("h".into()), None).unwrap();
        assert_eq!(ep.port, DEFAULT_REMOTE_PORT);
    }

    #[test]
    fn ssh_args_and_watch_script() {
        let args = ssh_args("n37", 9222);
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"ExitOnForwardFailure=yes".to_string()));
        assert!(args.contains(&"-N".to_string()));
        let r_idx = args.iter().position(|a| a == "-R").unwrap();
        assert_eq!(args[r_idx + 1], "127.0.0.1:9222:127.0.0.1:9222");
        assert_eq!(args.last().unwrap(), "n37");
        let script = watch_loop_script("n37", 9222);
        assert!(script.starts_with("while true; do ssh "));
        assert!(script.contains("'127.0.0.1:9222:127.0.0.1:9222'"));
        assert!(script.ends_with("sleep 3; done"));
    }

    #[test]
    fn parse_pid_record_handles_json_and_plain_number() {
        let rec = parse_pid_record("{\"pid\":123,\"host\":\"n37\"}\n").unwrap();
        assert_eq!(rec, PidRecord { pid: 123, host: "n37".into() });
        let rec = parse_pid_record("456\n").unwrap();
        assert_eq!(rec, PidRecord { pid: 456, host: String::new() });
        assert!(parse_pid_record("  ").is_none());
        assert!(parse_pid_record("abc").is_none());
    }

    #[test]
    fn status_from_text_reflects_liveness() {
        let cache = Path::new("/tmp/cache");
        let st =
            status_from_text(Some("{\"pid\":42,\"host\":\"n37\"}"), 9222, cache, None, &|pid| {
                pid == 42
            });
        assert!(st.running);
        assert_eq!(st.pid, Some(42));
        assert_eq!(st.host.as_deref(), Some("n37"));
        assert_eq!(st.pid_path, cache.join("remote-9222.pid"));
        assert_eq!(st.log_path, cache.join("remote-9222.log"));
        let st = status_from_text(Some("42"), 9222, cache, Some("cfg"), &|_| false);
        assert!(!st.running);
        assert_eq!(st.host.as_deref(), Some("cfg"));
        let st = status_from_text(None, 9222, cache, Some("cfg"), &|_| true);
        assert!(!st.running);
        assert_eq!(st.pid, None);
        assert_eq!(st.host.as_deref(), Some("cfg"));
    }

    #[test]
    fn probe_local_port_detects_listener() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(probe_local_port(port));
        drop(listener);
        assert!(!probe_local_port(port));
    }

    #[test]
    fn up_fails_without_spawning_when_port_closed() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded(home.path());
        let spawner =
            FakeSpawner { spec: RefCell::new(None), calls: std::cell::Cell::new(0), pid: 99 };
        let err = up(
            &loaded,
            Some("n37".into()),
            Some(9222),
            &|_| false,
            &spawner,
            &crate::system::RealSystem,
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("chrome://inspect/#remote-debugging"), "{msg}");
        assert_eq!(spawner.calls.get(), 0);
        assert!(!pid_path(&loaded.paths.cache_dir, 9222).exists());
    }

    #[test]
    fn up_spawns_writes_pid_and_is_idempotent() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded(home.path());
        let spawner = FakeSpawner {
            spec: RefCell::new(None),
            calls: std::cell::Cell::new(0),
            pid: std::process::id(),
        };
        let outcome = up(
            &loaded,
            Some("n37".into()),
            Some(9222),
            &|_| true,
            &spawner,
            &crate::system::RealSystem,
        )
        .unwrap();
        assert!(!outcome.already_running);
        assert!(outcome.status.running);
        assert_eq!(spawner.calls.get(), 1);
        let spec = spawner.spec.borrow().clone().unwrap();
        assert_eq!(spec.ssh_host, "n37");
        assert_eq!(spec.port, 9222);
        let pid_file = pid_path(&loaded.paths.cache_dir, 9222);
        let text = std::fs::read_to_string(&pid_file).unwrap();
        assert!(text.contains(&format!("\"pid\":{}", std::process::id())));

        // 第二次调用：pid 对应进程（当前测试进程）存活，不重复 spawn
        let again = up(
            &loaded,
            Some("n37".into()),
            Some(9222),
            &|_| panic!("不应探测端口"),
            &spawner,
            &crate::system::RealSystem,
        )
        .unwrap();
        assert!(again.already_running);
        assert_eq!(spawner.calls.get(), 1);
        assert_eq!(again.status.pid, Some(std::process::id()));
    }

    #[test]
    fn down_terminates_process_group_and_removes_pid() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded(home.path());
        let pid_file = pid_path(&loaded.paths.cache_dir, 9222);
        std::fs::create_dir_all(loaded.paths.cache_dir.clone()).unwrap();
        std::fs::write(&pid_file, "{\"pid\":777,\"host\":\"n37\"}\n").unwrap();
        let ctrl = FakeCtrl {
            alive: std::cell::Cell::new(true),
            terminated: RefCell::new(Vec::new()),
            killed: RefCell::new(Vec::new()),
        };
        let outcome =
            down_with(&loaded, Some("n37".into()), Some(9222), &crate::system::RealSystem, &ctrl)
                .unwrap();
        assert!(outcome.stopped);
        assert_eq!(outcome.pid, Some(777));
        assert!(!outcome.status.running);
        assert_eq!(*ctrl.terminated.borrow(), vec![777]);
        assert!(!pid_file.exists());

        // pid 文件不存在时也安全
        let outcome =
            down_with(&loaded, Some("n37".into()), Some(9222), &crate::system::RealSystem, &ctrl)
                .unwrap();
        assert!(!outcome.stopped);
        assert_eq!(outcome.pid, None);
    }

    #[test]
    fn parse_node_major_handles_versions() {
        assert_eq!(parse_node_major("v22.3.0\n9.1.0\n"), Some(22));
        assert_eq!(parse_node_major("20.11.1"), Some(20));
        assert_eq!(parse_node_major(""), None);
        assert_eq!(parse_node_major("npm: not found"), None);
    }

    #[test]
    fn setup_dry_run_lists_commands_without_executing() {
        let home = tempfile::tempdir().unwrap();
        let loaded = loaded(home.path());
        let out = run_setup("n37", true, &crate::system::RealSystem).unwrap();
        assert!(out.dry_run);
        assert_eq!(out.commands.len(), 2);
        assert!(out.commands[1].contains("npm install -g abx-cli"));
        assert!(out.commands[1].contains("abx init --as sink"));
        let _ = loaded;
    }
}
