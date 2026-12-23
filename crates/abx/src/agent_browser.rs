//! `agent-browser` 二进制解析、子进程调用与 JSON 输出解析。

use std::ffi::OsString;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use crate::config::LoadedConfig;

/// 查询 agent-browser 运行中 session 的抽象，便于在 watch / inject 测试里注入假实现。
pub trait SessionQuerier: Send + Sync {
    /// 列出当前活跃的 session 名（`agent-browser session list --json`）。
    ///
    /// # Errors
    ///
    /// 子进程执行失败或输出无法解析时返回错误。
    fn list_sessions(&self) -> Result<Vec<String>>;

    /// 取指定 session 的 CDP WebSocket URL（`agent-browser --session <name> --json get cdp-url`）。
    ///
    /// # Errors
    ///
    /// 子进程执行失败、session 不存在或输出无法解析时返回错误。
    fn cdp_url(&self, session: &str) -> Result<String>;
}

/// 解析到的真实 `agent-browser` 可执行文件。
#[derive(Debug, Clone)]
pub struct AgentBrowser {
    path: PathBuf,
}

impl AgentBrowser {
    /// 按 `ABX_AGENT_BROWSER` / 配置 `agent_browser_path` → `PATH` 顺序解析 `agent-browser`。
    ///
    /// `PATH` 解析会跳过指向 `abw` 自身（包括指向当前可执行文件的 shim）的候选，避免递归调用。
    ///
    /// # Errors
    ///
    /// 显式配置的路径不存在，或 `PATH` 中找不到可用的 `agent-browser` 时返回错误。
    pub fn resolve(loaded: &LoadedConfig) -> Result<Self> {
        if let Some(configured) = &loaded.config.agent_browser_path {
            let path = if let Ok(rest) = configured.strip_prefix("~") {
                loaded.paths.home.join(rest)
            } else {
                configured.clone()
            };
            if !path.is_file() {
                return Err(anyhow!(
                    "配置的 agent-browser 路径不存在: {}（检查 ABX_AGENT_BROWSER 或 config.toml 的 agent_browser_path）",
                    path.display()
                ));
            }
            return Ok(Self { path });
        }
        let self_exe = std::env::current_exe().ok();
        let path_var = std::env::var_os("PATH").unwrap_or_default();
        for dir in std::env::split_paths(&path_var) {
            for name in candidate_names() {
                let candidate = dir.join(&name);
                if !is_executable_file(&candidate) {
                    continue;
                }
                if is_same_executable(&candidate, self_exe.as_deref()) {
                    continue;
                }
                return Ok(Self { path: candidate });
            }
        }
        Err(anyhow!(
            "找不到 agent-browser 可执行文件。请安装（npm i -g agent-browser）或设置 ABX_AGENT_BROWSER / config.toml 的 agent_browser_path"
        ))
    }

    /// 解析到的可执行文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 执行子进程并返回 stdout 文本（失败时附带退出码与 stderr 摘要）。
    ///
    /// # Errors
    ///
    /// 进程无法启动或退出码非 0 时返回错误。
    pub fn run_output(&self, args: &[&str]) -> Result<String> {
        let output = Command::new(&self.path)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("执行 agent-browser 失败: {}", self.path.display()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow!(
                "agent-browser {} 退出码 {:?}: {}",
                args.join(" "),
                output.status.code(),
                truncate(stderr.trim(), 300)
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// 与 [`Self::run_output`] 相同，但超过 `timeout` 时终止子进程并返回超时错误。
    ///
    /// # Errors
    ///
    /// 进程无法启动、超时或退出码非 0 时返回错误。
    pub fn run_output_with_timeout(&self, args: &[&str], timeout: Duration) -> Result<String> {
        self.run_bounded(args, timeout, true)
    }

    /// 执行子进程但不向 stdout 输出任何内容（用于 profile bootstrap，避免污染用户命令输出）。
    ///
    /// 与 [`Self::run_output_with_timeout`] 一样受 `timeout` 约束：agent-browser 卡在
    /// daemon 启动或等确认时不能把 `abw` 永久挂住。
    ///
    /// # Errors
    ///
    /// 进程无法启动、超时或退出码非 0 时返回错误（附 stderr 摘要）。
    pub fn run_quiet(&self, args: &[String], timeout: Duration) -> Result<()> {
        self.run_bounded(args, timeout, false).map(|_| ())
    }

    /// 统一的带超时子进程执行：`capture_stdout` 为 true 时返回 stdout，否则丢弃。
    fn run_bounded<S: AsRef<std::ffi::OsStr>>(
        &self,
        args: &[S],
        timeout: Duration,
        capture_stdout: bool,
    ) -> Result<String> {
        let command_text = args
            .iter()
            .map(|arg| arg.as_ref().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        let mut child = Command::new(&self.path)
            .args(args)
            .stdin(Stdio::null())
            .stdout(if capture_stdout { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("执行 agent-browser 失败: {}", self.path.display()))?;
        let stdout_reader = if capture_stdout {
            let pipe = child.stdout.take().context("读取 agent-browser stdout 失败")?;
            Some(std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut reader = std::io::BufReader::new(pipe);
                let _ = reader.read_to_end(&mut buf);
                buf
            }))
        } else {
            None
        };
        let stderr_pipe = child.stderr.take().context("读取 agent-browser stderr 失败")?;
        let stderr_reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut reader = std::io::BufReader::new(stderr_pipe);
            let _ = reader.read_to_end(&mut buf);
            buf
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait().context("等待 agent-browser 退出失败")? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(reader) = stdout_reader {
                    let _ = reader.join();
                }
                let _ = stderr_reader.join();
                return Err(anyhow!(
                    "agent-browser {command_text} 执行超时（{}s）",
                    timeout.as_secs_f64()
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let stdout = stdout_reader.and_then(|reader| reader.join().ok()).unwrap_or_default();
        let stderr = stderr_reader.join().unwrap_or_default();
        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr);
            return Err(anyhow!(
                "agent-browser {command_text} 退出码 {:?}: {}",
                status.code(),
                truncate(stderr.trim(), 300)
            ));
        }
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    /// 取 `agent-browser --version` 输出（用于 doctor）。
    ///
    /// # Errors
    ///
    /// 子进程失败时返回错误。
    pub fn version(&self) -> Result<String> {
        Ok(self.run_output(&["--version"])?.trim().to_string())
    }
}

impl SessionQuerier for AgentBrowser {
    fn list_sessions(&self) -> Result<Vec<String>> {
        let stdout = self.run_output(&["session", "list", "--json"])?;
        let value = parse_json_output(&stdout)?;
        if value.get("success") == Some(&Value::Bool(false)) {
            return Err(anyhow!("agent-browser session list 返回失败: {value}"));
        }
        let sessions = value
            .get("data")
            .and_then(|d| d.get("sessions"))
            .and_then(Value::as_array)
            .ok_or_else(|| {
                anyhow!("无法从 agent-browser 输出解析 data.sessions: {}", truncate(&stdout, 200))
            })?;
        let mut out = Vec::with_capacity(sessions.len());
        for item in sessions {
            if let Some(name) = item.as_str() {
                out.push(name.to_string());
            }
        }
        Ok(out)
    }

    fn cdp_url(&self, session: &str) -> Result<String> {
        let stdout = self.run_output(&["--session", session, "--json", "get", "cdp-url"])?;
        let value = parse_json_output(&stdout)?;
        if value.get("success") == Some(&Value::Bool(false)) {
            let message = value.get("error").and_then(Value::as_str).unwrap_or("未知错误");
            return Err(anyhow!("agent-browser 取 session `{session}` 的 cdp-url 失败: {message}"));
        }
        value
            .get("data")
            .and_then(|d| d.get("cdpUrl"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                anyhow!("无法从 agent-browser 输出解析 data.cdpUrl: {}", truncate(&stdout, 200))
            })
    }
}

/// 解析子进程 JSON 输出：允许前面混有日志行（从第一个以 `{` 开头的行起解析）。
///
/// # Errors
///
/// 找不到 JSON 或解析失败时返回错误。
pub fn parse_json_output(output: &str) -> Result<Value> {
    let trimmed = output.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Ok(value);
    }
    let mut offset = 0usize;
    for line in output.split_inclusive('\n') {
        let line_trimmed = line.trim_start();
        if line_trimmed.starts_with('{') {
            let start = offset + (line.len() - line_trimmed.len());
            let rest = output[start..].trim();
            if let Ok(value) = serde_json::from_str::<Value>(rest) {
                return Ok(value);
            }
        }
        offset += line.len();
    }
    Err(anyhow!("无法从输出中解析 JSON: {}", truncate(trimmed, 200)))
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn candidate_names() -> Vec<OsString> {
    let mut names = vec![OsString::from("agent-browser")];
    if cfg!(windows) {
        names.push(OsString::from("agent-browser.exe"));
        names.push(OsString::from("agent-browser.cmd"));
    }
    names
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn is_same_executable(candidate: &Path, self_exe: Option<&Path>) -> bool {
    let Some(self_exe) = self_exe else {
        return false;
    };
    if candidate == self_exe {
        return true;
    }
    match (std::fs::canonicalize(candidate), std::fs::canonicalize(self_exe)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pure_json() {
        let value = parse_json_output(r#"{"success":true,"data":{"sessions":["a"]}}"#).unwrap();
        assert_eq!(value["data"]["sessions"][0], "a");
    }

    #[test]
    fn parses_json_after_leading_log_lines() {
        let output = "Starting browser...\nwarning: something\n{\"success\":true,\"data\":{\"cdpUrl\":\"ws://127.0.0.1:1/x\"}}\n";
        let value = parse_json_output(output).unwrap();
        assert_eq!(value["data"]["cdpUrl"], "ws://127.0.0.1:1/x");
    }

    #[test]
    fn parses_pretty_json_after_log_line() {
        let output =
            "log line\n{\n  \"success\": true,\n  \"data\": {\n    \"sessions\": []\n  }\n}\n";
        let value = parse_json_output(output).unwrap();
        assert_eq!(value["success"], true);
    }

    #[test]
    fn rejects_output_without_json() {
        assert!(parse_json_output("no json here").is_err());
        assert!(parse_json_output("{broken").is_err());
    }
}
