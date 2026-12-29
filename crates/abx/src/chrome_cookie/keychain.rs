//! macOS 钥匙串访问：通过 `/usr/bin/security` 读取 Chrome Safe Storage 密码并执行
//! 一次性 partition 授权（含重复条目合并）；Linux Secret Service 读取实现在
//! `linux_keyring` 模块。
//!
//! 已知限制：`security` CLI 只支持通过 `-k`/`-w` 参数传密码，调用瞬间本机其他用户
//! 可能通过 `ps` 看到；当前不清零 `String` 内的密码副本（仅尽快释放）。

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Chrome Safe Storage 钥匙串条目的 service。
pub const SAFE_STORAGE_SERVICE: &str = "Chrome Safe Storage";
/// Chrome Safe Storage 钥匙串条目的 account。
pub const SAFE_STORAGE_ACCOUNT: &str = "Chrome";
/// 通过 `security` CLI 访问所需的最小 partition list（Apple 签名工具免交互，且与 abx 升级无关）。
pub const PARTITION_LIST: &str = "apple-tool:,apple:";
/// 授权后验证条目可读的超时。
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// 授权/修改钥匙串命令的超时。
const SETUP_TIMEOUT: Duration = Duration::from_secs(20);
const SECURITY_BINARY: &str = "/usr/bin/security";
const DUMP_SERVICE_MARKER: &str = "\"svce\"<blob>=\"Chrome Safe Storage\"";

/// 一次 `security` 命令输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityOutput {
    /// 是否成功退出。
    pub success: bool,
    /// 退出码（信号终止时为 None）。
    pub code: Option<i32>,
    /// 标准输出。
    pub stdout: String,
    /// 标准错误。
    pub stderr: String,
}

/// 调用 `security` 进程自身失败（spawn/等待/超时）。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecurityCliError {
    /// 进程启动或等待失败。
    #[error("执行 security 失败: {0}")]
    Io(String),
    /// 命令在超时前未结束（可能卡在系统授权弹窗）。
    #[error("执行 security 超时")]
    Timeout,
}

/// 可注入的 `security` CLI 抽象（测试使用 fake 实现）。
pub trait SecurityCli {
    /// 执行一条 `security` 命令并返回输出（stdin 固定为 null）。
    ///
    /// # Errors
    ///
    /// 无法启动进程或超过 `timeout` 时返回错误。
    fn run(&self, args: &[&str], timeout: Duration) -> Result<SecurityOutput, SecurityCliError>;
}

/// 真实实现：固定调用 `/usr/bin/security`。
#[derive(Debug, Clone, Copy, Default)]
pub struct RealSecurityCli;

impl SecurityCli for RealSecurityCli {
    fn run(&self, args: &[&str], timeout: Duration) -> Result<SecurityOutput, SecurityCliError> {
        run_security_command(SECURITY_BINARY, args, timeout)
    }
}

/// 钥匙串访问错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeychainError {
    /// 读取/操作超时（通常意味着卡在 GUI 授权弹窗）。
    #[error("读取 Chrome Safe Storage 钥匙串条目超时")]
    Timeout,
    /// 未授权访问（User interaction is not allowed）。
    #[error("钥匙串未授权访问 Chrome Safe Storage（User interaction is not allowed）")]
    NoGrant,
    /// 登录钥匙串/系统 keyring 已锁定。
    #[error("钥匙串/系统 keyring 已锁定")]
    Locked,
    /// 未找到 Chrome Safe Storage 条目。
    #[error("未找到 Chrome Safe Storage 钥匙串条目（请确认 Chrome 已在本机运行过）")]
    MissingItem,
    /// 其它 `security` / Secret Service 命令失败（错误文本已脱敏，不含密码）。
    #[error("Keychain/Secret Service 操作失败: {0}")]
    CommandFailed(String),
    /// Linux Secret Service 或会话总线不可用。
    #[error("Linux Secret Service 不可用: {0}")]
    SecretServiceUnavailable(String),
    /// 当前平台不支持 Chrome Safe Storage 读取。
    #[error("当前平台不支持 Chrome Safe Storage 读取（仅 macOS/Linux Chrome Cookie source 可用）")]
    UnsupportedPlatform,
}

impl KeychainError {
    /// 是否应归类为“需要用户授权/解锁”（macOS 据此暂停后台导出，Linux 仅记录状态并自动重试）。
    #[must_use]
    pub const fn is_needs_authorization(&self) -> bool {
        matches!(self, Self::Timeout | Self::NoGrant | Self::Locked)
    }
}

/// 读取 Chrome Safe Storage 密码（10 秒超时，避免后台卡在系统弹窗）。
///
/// # Errors
///
/// 进程超时、被拒绝、条目不存在或其它 `security` 失败时返回错误。
pub fn read_safe_storage_password(cli: &dyn SecurityCli) -> Result<String, KeychainError> {
    let out = run_checked(
        cli,
        &["find-generic-password", "-a", SAFE_STORAGE_ACCOUNT, "-s", SAFE_STORAGE_SERVICE, "-w"],
        READ_TIMEOUT,
        &[],
    )?;
    let password = out.stdout.trim_end_matches(['\r', '\n']).to_string();
    if password.is_empty() {
        return Err(KeychainError::MissingItem);
    }
    Ok(password)
}

/// 统计 Chrome Safe Storage 条目数量。
///
/// # Errors
///
/// `security dump-keychain` 失败时返回错误。
pub fn count_safe_storage_items(cli: &dyn SecurityCli) -> Result<usize, KeychainError> {
    let out = run_checked(cli, &["dump-keychain"], SETUP_TIMEOUT, &[])?;
    Ok(out.stdout.lines().filter(|line| line.contains(DUMP_SERVICE_MARKER)).count())
}

/// 执行一次性钥匙串授权：设置 partition list、合并重复条目并验证可读。
///
/// 不保存登录密码，所有错误信息都不会包含密码。
///
/// # Errors
///
/// 设置分区、读取/重建条目或最终验证失败时返回错误；读取现有值失败时不会删除任何条目。
pub fn setup_partition_access(
    cli: &dyn SecurityCli,
    login_password: &str,
) -> Result<(), KeychainError> {
    // 登录钥匙串可能处于锁定状态（例如非 GUI/SSH 会话），先显式解锁再读取或合并条目。
    unlock_keychain(cli, login_password)?;
    set_partition_list(cli, login_password)?;
    // 无法确认条目数量时不合并（按 1 条处理）：宁可不合并，也不误删唯一条目。
    let count = count_safe_storage_items(cli).unwrap_or(1);
    if count > 1 {
        // 先读出原值；读失败绝不删除，避免把 Chrome 的 Cookie 密钥换掉。
        let existing = read_safe_storage_password(cli)?;
        let mut deleted = 0_usize;
        for _ in 0..count {
            match delete_safe_storage_item(cli) {
                Ok(()) => deleted += 1,
                Err(KeychainError::MissingItem) => break,
                Err(err) => {
                    if deleted > 0
                        && let Err(restore_err) = add_safe_storage_item(cli, &existing)
                            .and_then(|()| set_partition_list(cli, login_password))
                    {
                        return Err(KeychainError::CommandFailed(format!(
                            "合并重复 Chrome Safe Storage 条目失败（已删除 {deleted} 条且恢复失败，需人工恢复）: 原错误: {err}; 恢复错误: {restore_err}"
                        )));
                    }
                    return Err(err);
                }
            }
        }
        if deleted == 0 {
            return Err(KeychainError::CommandFailed(
                "无法删除重复的 Chrome Safe Storage 条目".to_string(),
            ));
        }
        if let Err(err) = add_safe_storage_item(cli, &existing) {
            return Err(KeychainError::CommandFailed(format!(
                "重建 Chrome Safe Storage 条目失败（原有 {count} 条已删除，当前钥匙串可能没有 Safe Storage 条目，需人工恢复）: {err}"
            )));
        }
        // 新建条目会重置 partition list，需要再次设置。
        set_partition_list(cli, login_password)?;
    }
    let _verified = read_safe_storage_password(cli)?;
    Ok(())
}

fn unlock_keychain(cli: &dyn SecurityCli, login_password: &str) -> Result<(), KeychainError> {
    match run_checked(
        cli,
        &["unlock-keychain", "-p", login_password],
        SETUP_TIMEOUT,
        &[login_password],
    ) {
        Ok(_) => Ok(()),
        Err(_) => Err(KeychainError::Locked),
    }
}

fn set_partition_list(cli: &dyn SecurityCli, login_password: &str) -> Result<(), KeychainError> {
    let _ = run_checked(
        cli,
        &[
            "set-generic-password-partition-list",
            "-S",
            PARTITION_LIST,
            "-k",
            login_password,
            "-s",
            SAFE_STORAGE_SERVICE,
            "-a",
            SAFE_STORAGE_ACCOUNT,
        ],
        SETUP_TIMEOUT,
        &[login_password],
    )?;
    Ok(())
}

fn delete_safe_storage_item(cli: &dyn SecurityCli) -> Result<(), KeychainError> {
    let _ = run_checked(
        cli,
        &["delete-generic-password", "-a", SAFE_STORAGE_ACCOUNT, "-s", SAFE_STORAGE_SERVICE],
        SETUP_TIMEOUT,
        &[],
    )?;
    Ok(())
}

fn add_safe_storage_item(cli: &dyn SecurityCli, password: &str) -> Result<(), KeychainError> {
    let _ = run_checked(
        cli,
        &[
            "add-generic-password",
            "-a",
            SAFE_STORAGE_ACCOUNT,
            "-s",
            SAFE_STORAGE_SERVICE,
            "-w",
            password,
        ],
        SETUP_TIMEOUT,
        &[password],
    )?;
    Ok(())
}

fn run_checked(
    cli: &dyn SecurityCli,
    args: &[&str],
    timeout: Duration,
    secrets: &[&str],
) -> Result<SecurityOutput, KeychainError> {
    let out = cli.run(args, timeout).map_err(|err| match err {
        SecurityCliError::Timeout => KeychainError::Timeout,
        SecurityCliError::Io(message) => {
            KeychainError::CommandFailed(sanitize_output(&message, secrets))
        }
    })?;
    if out.success { Ok(out) } else { Err(classify_failure(&out, secrets)) }
}

fn classify_failure(output: &SecurityOutput, secrets: &[&str]) -> KeychainError {
    let lower = output.stderr.to_ascii_lowercase();
    if output.code == Some(44)
        || lower.contains("could not be found")
        || lower.contains("could not find")
        || lower.contains("unable to find")
        || lower.contains("item not found")
    {
        return KeychainError::MissingItem;
    }
    if output.code == Some(36)
        || lower.contains("-25308")
        || lower.contains("user interaction is not allowed")
        || lower.contains("interaction is not allowed")
        || lower.contains("keychain is locked")
        || lower.contains("keychain locked")
    {
        // 与上游 agentcookie 一致：交互被禁止 / 钥匙串锁定都归为瞬态 Locked，
        // 同样会进入 needs_authorization 暂停态。真机上 `security find-generic-password`
        // 在非 GUI 会话被拒绝时可能只返回退出码 36 且 stderr 为空，因此也按退出码识别。
        return KeychainError::Locked;
    }
    let detail = sanitize_output(&output.stderr, secrets);
    let code = output.code.unwrap_or(-1);
    if detail.is_empty() {
        KeychainError::CommandFailed(format!("security 退出码 {code}"))
    } else {
        KeychainError::CommandFailed(format!("security 退出码 {code}: {detail}"))
    }
}

fn sanitize_output(raw: &str, secrets: &[&str]) -> String {
    let mut redacted = raw.to_string();
    for secret in secrets {
        if !secret.is_empty() {
            redacted = redacted.replace(secret, "<redacted>");
        }
    }
    let cleaned: String =
        redacted.chars().map(|ch| if ch.is_control() { ' ' } else { ch }).collect();
    let compact = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = compact.chars().take(200).collect();
    if compact.chars().count() > 200 {
        out.push('…');
    }
    out
}

fn run_security_command(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<SecurityOutput, SecurityCliError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| SecurityCliError::Io(err.to_string()))?;
    let stdout_handle = child.stdout.take().map(spawn_reader);
    let stderr_handle = child.stderr.take().map(spawn_reader);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = join_reader(stdout_handle);
                let _ = join_reader(stderr_handle);
                return Err(SecurityCliError::Io(err.to_string()));
            }
        }
    };
    let stdout = join_reader(stdout_handle);
    let stderr = join_reader(stderr_handle);
    let Some(status) = status else {
        return Err(SecurityCliError::Timeout);
    };
    Ok(SecurityOutput { success: status.success(), code: status.code(), stdout, stderr })
}

fn spawn_reader(mut reader: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    })
}

fn join_reader(handle: Option<std::thread::JoinHandle<String>>) -> String {
    handle.and_then(|handle| handle.join().ok()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;

    struct FakeSecurityCli {
        calls: RefCell<Vec<Vec<String>>>,
        responses: RefCell<VecDeque<Result<SecurityOutput, SecurityCliError>>>,
    }

    impl FakeSecurityCli {
        fn new(responses: Vec<Result<SecurityOutput, SecurityCliError>>) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                responses: RefCell::new(responses.into_iter().collect()),
            }
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.borrow().clone()
        }
    }

    impl SecurityCli for FakeSecurityCli {
        fn run(
            &self,
            args: &[&str],
            _timeout: Duration,
        ) -> Result<SecurityOutput, SecurityCliError> {
            self.calls.borrow_mut().push(args.iter().map(|arg| (*arg).to_string()).collect());
            self.responses.borrow_mut().pop_front().expect("fake security 响应不足")
        }
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "测试 fake CLI 响应统一使用 Result 便于与错误响应混用"
    )]
    fn ok(stdout: &str) -> Result<SecurityOutput, SecurityCliError> {
        Ok(SecurityOutput {
            success: true,
            code: Some(0),
            stdout: stdout.to_string(),
            stderr: String::new(),
        })
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "测试 fake CLI 响应统一使用 Result 便于与成功响应混用"
    )]
    fn fail(code: i32, stderr: &str) -> Result<SecurityOutput, SecurityCliError> {
        Ok(SecurityOutput {
            success: false,
            code: Some(code),
            stdout: String::new(),
            stderr: stderr.to_string(),
        })
    }

    #[test]
    fn reads_password_and_trims_newline() {
        let cli = FakeSecurityCli::new(vec![ok("chrome-secret\n")]);
        assert_eq!(read_safe_storage_password(&cli).unwrap(), "chrome-secret");
        let calls = cli.calls();
        assert_eq!(
            calls[0],
            vec!["find-generic-password", "-a", "Chrome", "-s", "Chrome Safe Storage", "-w"]
        );
    }

    #[test]
    fn classifies_timeout_and_keychain_errors() {
        let timeout = FakeSecurityCli::new(vec![Err(SecurityCliError::Timeout)]);
        let err = read_safe_storage_password(&timeout).unwrap_err();
        assert_eq!(err, KeychainError::Timeout);
        assert!(err.is_needs_authorization());

        for (code, stderr, expected) in [
            (44, "", KeychainError::MissingItem),
            (
                1,
                "The specified item could not be found in the keychain.",
                KeychainError::MissingItem,
            ),
            (
                36,
                "security: SecKeychainSearchCopyNext: User interaction is not allowed.",
                KeychainError::Locked,
            ),
            (36, "", KeychainError::Locked),
            (1, "error -25308", KeychainError::Locked),
            (1, "The specified keychain is locked.", KeychainError::Locked),
        ] {
            let cli = FakeSecurityCli::new(vec![fail(code, stderr)]);
            assert_eq!(read_safe_storage_password(&cli).unwrap_err(), expected);
        }

        let failed = FakeSecurityCli::new(vec![fail(1, "boom\nline2")]);
        let err = read_safe_storage_password(&failed).unwrap_err();
        assert!(!err.is_needs_authorization());
        assert!(format!("{err}").contains("退出码 1"), "{err}");
    }

    const TWO_ITEMS: &str =
        "\"svce\"<blob>=\"Chrome Safe Storage\"\n\"svce\"<blob>=\"Chrome Safe Storage\"\n";

    #[test]
    fn setup_single_item_unlocks_sets_partition_and_verifies() {
        let cli = FakeSecurityCli::new(vec![
            ok(""),
            ok(""),
            ok("\"svce\"<blob>=\"Chrome Safe Storage\"\n"),
            ok("chrome-pw\n"),
        ]);
        setup_partition_access(&cli, "login-pass").unwrap();
        let calls = cli.calls();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0], vec!["unlock-keychain", "-p", "login-pass"]);
        assert_eq!(
            calls[1],
            vec![
                "set-generic-password-partition-list",
                "-S",
                "apple-tool:,apple:",
                "-k",
                "login-pass",
                "-s",
                "Chrome Safe Storage",
                "-a",
                "Chrome",
            ]
        );
        assert_eq!(calls[2], vec!["dump-keychain"]);
        assert_eq!(calls[3][0], "find-generic-password");
    }

    #[test]
    fn setup_collapses_duplicate_items_preserving_original_value() {
        let cli = FakeSecurityCli::new(vec![
            ok(""),
            ok(""),
            ok(TWO_ITEMS),
            ok("original-pw\n"),
            ok(""),
            ok(""),
            ok(""),
            ok(""),
            ok("original-pw\n"),
        ]);
        setup_partition_access(&cli, "login-pass").unwrap();
        let calls = cli.calls();
        assert_eq!(calls.len(), 9);
        assert_eq!(calls[0][0], "unlock-keychain");
        assert_eq!(calls[4][0], "delete-generic-password");
        assert_eq!(calls[5][0], "delete-generic-password");
        assert_eq!(calls[6][0], "add-generic-password");
        assert_eq!(calls[6][6], "original-pw");
        assert_eq!(calls[7][0], "set-generic-password-partition-list");
        assert_eq!(calls[8][0], "find-generic-password");
    }

    #[test]
    fn setup_refuses_to_delete_when_reading_existing_value_fails() {
        let cli = FakeSecurityCli::new(vec![
            ok(""),
            ok(""),
            ok(TWO_ITEMS),
            fail(36, "User interaction is not allowed."),
        ]);
        let err = setup_partition_access(&cli, "login-pass").unwrap_err();
        assert_eq!(err, KeychainError::Locked);
        let calls = cli.calls();
        assert_eq!(calls.len(), 4);
        assert!(calls.iter().all(|args| args[0] != "delete-generic-password"));
        assert!(!format!("{err}").contains("login-pass"));
    }

    #[test]
    fn unlock_failure_is_locked_without_leaking_password() {
        let cli = FakeSecurityCli::new(vec![fail(1, "failed -p super-secret-login")]);
        let err = setup_partition_access(&cli, "super-secret-login").unwrap_err();
        assert_eq!(err, KeychainError::Locked);
        assert!(!format!("{err}").contains("super-secret-login"));
        assert_eq!(cli.calls().len(), 1);
    }

    #[test]
    fn set_partition_failure_redacts_login_password() {
        let cli = FakeSecurityCli::new(vec![
            ok(""),
            fail(1, "set partition failed -k super-secret-login"),
        ]);
        let err = setup_partition_access(&cli, "super-secret-login").unwrap_err();
        let message = format!("{err}");
        assert!(message.contains("<redacted>"), "{message}");
        assert!(!message.contains("super-secret-login"), "{message}");
    }

    #[test]
    fn rebuild_failure_reports_possible_data_loss_and_redacts_value() {
        let cli = FakeSecurityCli::new(vec![
            ok(""),
            ok(""),
            ok(TWO_ITEMS),
            ok("original-pw\n"),
            ok(""),
            ok(""),
            fail(1, "add failed -w original-pw"),
        ]);
        let err = setup_partition_access(&cli, "login-pass").unwrap_err();
        let message = format!("{err}");
        assert!(message.contains("需人工恢复"), "{message}");
        assert!(message.contains("原有 2 条已删除"), "{message}");
        assert!(message.contains("<redacted>"), "{message}");
        assert!(!message.contains("original-pw"), "{message}");
        assert!(!message.contains("login-pass"), "{message}");
    }

    #[test]
    fn partial_delete_restore_failure_is_reported() {
        let cli = FakeSecurityCli::new(vec![
            ok(""),
            ok(""),
            ok(TWO_ITEMS),
            ok("original-pw\n"),
            ok(""),
            fail(1, "delete boom"),
            fail(1, "add restore failed -w original-pw"),
        ]);
        let err = setup_partition_access(&cli, "login-pass").unwrap_err();
        let message = format!("{err}");
        assert!(message.contains("已删除 1 条且恢复失败"), "{message}");
        assert!(message.contains("需人工恢复"), "{message}");
        assert!(message.contains("delete boom"), "{message}");
        assert!(!message.contains("original-pw"), "{message}");
        assert_eq!(cli.calls().len(), 7);
    }

    #[test]
    fn partial_delete_restore_success_keeps_single_item_and_returns_error() {
        let cli = FakeSecurityCli::new(vec![
            ok(""),
            ok(""),
            ok(TWO_ITEMS),
            ok("original-pw\n"),
            ok(""),
            fail(1, "delete boom"),
            ok(""),
            ok(""),
        ]);
        let err = setup_partition_access(&cli, "login-pass").unwrap_err();
        let message = format!("{err}");
        assert!(message.contains("delete boom"), "{message}");
        let calls = cli.calls();
        assert_eq!(calls.len(), 8);
        assert_eq!(calls[6][0], "add-generic-password");
        assert_eq!(calls[6][6], "original-pw");
        assert_eq!(calls[7][0], "set-generic-password-partition-list");
    }

    #[test]
    fn dump_failure_falls_back_to_single_item_without_deleting() {
        let cli =
            FakeSecurityCli::new(vec![ok(""), ok(""), fail(1, "dump failed"), ok("chrome-pw\n")]);
        setup_partition_access(&cli, "login-pass").unwrap();
        let calls = cli.calls();
        assert_eq!(calls.len(), 4);
        assert!(calls.iter().all(|args| args[0] != "delete-generic-password"));
    }

    #[cfg(unix)]
    #[test]
    fn process_runner_kills_hung_command_on_timeout() {
        let err = run_security_command("/bin/sh", &["-c", "sleep 5"], Duration::from_millis(100))
            .unwrap_err();
        assert_eq!(err, SecurityCliError::Timeout);
    }
}
