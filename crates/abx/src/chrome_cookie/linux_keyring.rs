//! Linux Secret Service（GNOME Keyring / libsecret 等）访问：读取 Chrome 的
//! Chrome Safe Storage 密钥材料。
//!
//! Linux Chrome 使用 `v11` 前缀时，密钥保存在 Secret Service 中：官方 Chrome 条目
//! 属性为 `application=chrome`、标签 `Chrome Safe Storage`，Chromium 为
//! `application=chromium`、标签 `Chromium Safe Storage`。本模块按 Chrome 优先、
//! Chromium 兜底查找，且不会主动调用可能弹出 GUI 对话框的 unlock 流程。
//!
//! 已知限制：与 macOS `keychain` 模块一致，读取到的 secret 与派生密钥在当前内存
//! 释放前不做显式 zeroize。

use std::collections::HashMap;
use std::io;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use secret_service::EncryptionType;
use secret_service::blocking::{Item, SecretService};

use super::keychain::KeychainError;

const MAX_ERROR_LEN: usize = 200;
/// 与 macOS `security` 读取超时对齐，避免 D-Bus/keyring 卡住 source worker。
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_UNAVAILABLE_DETAIL: &str = "未找到 D-Bus 会话或 Secret Service 提供者";
const SERVICE_UNAVAILABLE_DETAIL: &str =
    "未找到 Secret Service 提供者（请安装或启动 GNOME Keyring/libsecret）";
const CHROME_SERVICE: (&str, &str) = ("chrome", "Chrome Safe Storage");
const CHROMIUM_SERVICE: (&str, &str) = ("chromium", "Chromium Safe Storage");

/// 读取本机 Chrome/Chromium 的 Safe Storage 密钥材料；找不到时返回 [`KeychainError`]。
///
/// # Errors
///
/// D-Bus/Secret Service 不可用、keyring 锁定、条目不存在或读取失败时返回错误。
pub fn read_chrome_safe_storage() -> Result<Vec<u8>, KeychainError> {
    with_read_timeout(READ_TIMEOUT, read_chrome_safe_storage_inner)
}

/// 在独立线程中执行阻塞读取并施加统一总超时；内部 D-Bus 调用同时配置方法超时，
/// 确保超时后的线程也能自行退出而不是永久挂住。
fn with_read_timeout<T: Send + 'static>(
    timeout: Duration,
    operation: impl FnOnce() -> Result<T, KeychainError> + Send + 'static,
) -> Result<T, KeychainError> {
    let (tx, rx) = mpsc::sync_channel(1);
    let handle = thread::Builder::new()
        .name("abx-linux-keyring".to_string())
        .spawn(move || {
            let _ = tx.send(operation());
        })
        .map_err(|err| {
            KeychainError::CommandFailed(sanitize_error(&format!(
                "启动 keyring 读取线程失败: {err}"
            )))
        })?;
    match rx.recv_timeout(timeout) {
        Ok(result) => {
            let _ = handle.join();
            result
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Err(KeychainError::Timeout),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let _ = handle.join();
            Err(KeychainError::CommandFailed("keyring 读取线程异常退出".to_string()))
        }
    }
}

fn read_chrome_safe_storage_inner() -> Result<Vec<u8>, KeychainError> {
    let connection = zbus::block_on(async {
        zbus::connection::Builder::session().method_timeout(READ_TIMEOUT).build().await
    })
    .map_err(|err| map_zbus_error(&err))?;
    let service = SecretService::connect_with_existing(EncryptionType::Plain, connection)
        .map_err(map_secret_service_error)?;
    let mut saw_locked = false;
    for (application, expected_label) in [CHROME_SERVICE, CHROMIUM_SERVICE] {
        let attributes = HashMap::from([("application", application)]);
        let found = service.search_items(attributes).map_err(map_secret_service_error)?;
        saw_locked |= !found.locked.is_empty();
        if found.unlocked.is_empty() {
            continue;
        }
        match pick_safe_storage_secret(&found.unlocked, expected_label) {
            Ok(secret) => return Ok(secret),
            Err(KeychainError::MissingItem) => {}
            Err(err) => return Err(err),
        }
    }
    if saw_locked { Err(KeychainError::Locked) } else { Err(KeychainError::MissingItem) }
}

fn pick_safe_storage_secret(
    unlocked: &[Item<'_>],
    expected_label: &str,
) -> Result<Vec<u8>, KeychainError> {
    let mut labels = Vec::with_capacity(unlocked.len());
    for item in unlocked {
        let label = item.get_label().map_err(map_secret_service_error)?;
        labels.push(label);
    }
    // 精确标签优先；标签不匹配时只兜底非 Control 条目，避免误读
    // `Chrome Safe Storage Control` 控制器密钥导致所有 v11 Cookie 解密失败。
    for index in candidate_indexes(&labels, expected_label) {
        let secret = unlocked[index].get_secret().map_err(map_secret_service_error)?;
        if !secret.is_empty() {
            return Ok(secret);
        }
    }
    Err(KeychainError::MissingItem)
}

fn candidate_indexes(labels: &[String], expected_label: &str) -> Vec<usize> {
    let mut out = Vec::new();
    if let Some(index) = labels.iter().position(|label| label == expected_label) {
        out.push(index);
    }
    for (index, label) in labels.iter().enumerate() {
        if out.contains(&index) || is_control_label(label) {
            continue;
        }
        out.push(index);
    }
    out
}

fn is_control_label(label: &str) -> bool {
    label.to_ascii_lowercase().contains("control")
}

fn map_secret_service_error(error: secret_service::Error) -> KeychainError {
    match error {
        secret_service::Error::Locked
        | secret_service::Error::Prompt
        | secret_service::Error::PromptDisconnected => KeychainError::Locked,
        secret_service::Error::NoResult => KeychainError::MissingItem,
        secret_service::Error::Unavailable => {
            KeychainError::SecretServiceUnavailable(SESSION_UNAVAILABLE_DETAIL.to_string())
        }
        secret_service::Error::Zbus(error) => map_zbus_error(&error),
        secret_service::Error::ZbusFdo(error) => map_zbus_fdo_error(&error),
        other => KeychainError::CommandFailed(sanitize_error(&other.to_string())),
    }
}

fn map_zbus_error(error: &zbus::Error) -> KeychainError {
    if zbus_error_is_timeout(error) {
        return KeychainError::Timeout;
    }
    if zbus_error_is_service_unavailable(error) {
        return KeychainError::SecretServiceUnavailable(SERVICE_UNAVAILABLE_DETAIL.to_string());
    }
    KeychainError::CommandFailed(sanitize_error(&error.to_string()))
}

fn map_zbus_fdo_error(error: &zbus::fdo::Error) -> KeychainError {
    if fdo_error_is_timeout(error) {
        return KeychainError::Timeout;
    }
    if fdo_error_is_service_unavailable(error) {
        return KeychainError::SecretServiceUnavailable(SERVICE_UNAVAILABLE_DETAIL.to_string());
    }
    KeychainError::CommandFailed(sanitize_error(&error.to_string()))
}

fn zbus_error_is_timeout(error: &zbus::Error) -> bool {
    match error {
        zbus::Error::InputOutput(error) | zbus::Error::Connection(error, _) => {
            error.kind() == io::ErrorKind::TimedOut
        }
        zbus::Error::FDO(error) => fdo_error_is_timeout(error.as_ref()),
        _ => false,
    }
}

fn fdo_error_is_timeout(error: &zbus::fdo::Error) -> bool {
    match error {
        zbus::fdo::Error::Timeout(_)
        | zbus::fdo::Error::TimedOut(_)
        | zbus::fdo::Error::NoReply(_) => true,
        zbus::fdo::Error::ZBus(error) => zbus_error_is_timeout(error),
        _ => false,
    }
}

fn zbus_error_is_service_unavailable(error: &zbus::Error) -> bool {
    match error {
        zbus::Error::FDO(error) => fdo_error_is_service_unavailable(error.as_ref()),
        zbus::Error::MethodError(name, _, _) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.NameHasNoOwner"
        ),
        _ => false,
    }
}

fn fdo_error_is_service_unavailable(error: &zbus::fdo::Error) -> bool {
    match error {
        zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_) => true,
        zbus::fdo::Error::ZBus(error) => zbus_error_is_service_unavailable(error),
        _ => false,
    }
}

fn sanitize_error(raw: &str) -> String {
    let cleaned: String = raw.chars().map(|ch| if ch.is_control() { ' ' } else { ch }).collect();
    let compact = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = compact.chars().take(MAX_ERROR_LEN).collect();
    if compact.chars().count() > MAX_ERROR_LEN {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;

    #[test]
    fn maps_locked_prompt_and_unavailable_errors() {
        assert_eq!(map_secret_service_error(secret_service::Error::Locked), KeychainError::Locked);
        assert_eq!(map_secret_service_error(secret_service::Error::Prompt), KeychainError::Locked);
        assert_eq!(
            map_secret_service_error(secret_service::Error::PromptDisconnected),
            KeychainError::Locked
        );
        let unavailable = map_secret_service_error(secret_service::Error::Unavailable);
        assert!(matches!(unavailable, KeychainError::SecretServiceUnavailable(_)));
        assert!(!unavailable.is_needs_authorization());
        assert_eq!(
            map_secret_service_error(secret_service::Error::NoResult),
            KeychainError::MissingItem
        );
    }

    #[test]
    fn maps_timeout_and_missing_service_errors() {
        let timeout =
            zbus::Error::InputOutput(Arc::new(io::Error::new(io::ErrorKind::TimedOut, "timeout")));
        assert_eq!(
            map_secret_service_error(secret_service::Error::Zbus(timeout)),
            KeychainError::Timeout
        );
        assert_eq!(
            map_secret_service_error(secret_service::Error::ZbusFdo(zbus::fdo::Error::Timeout(
                "timeout".into()
            ))),
            KeychainError::Timeout
        );

        let service_unknown = secret_service::Error::Zbus(zbus::Error::FDO(Box::new(
            zbus::fdo::Error::ServiceUnknown("org.freedesktop.secrets".into()),
        )));
        let mapped = map_secret_service_error(service_unknown);
        assert!(
            matches!(mapped, KeychainError::SecretServiceUnavailable(ref message) if message.contains("GNOME Keyring")),
            "{mapped:?}"
        );
        let name_has_no_owner =
            secret_service::Error::ZbusFdo(zbus::fdo::Error::NameHasNoOwner("secrets".into()));
        assert!(matches!(
            map_secret_service_error(name_has_no_owner),
            KeychainError::SecretServiceUnavailable(_)
        ));
    }

    #[test]
    fn selects_exact_label_before_non_control_fallback() {
        let labels = [
            "Chrome Safe Storage Control".to_string(),
            "Chrome Safe Storage".to_string(),
            "Other Safe Storage".to_string(),
        ];
        assert_eq!(candidate_indexes(&labels, "Chrome Safe Storage"), vec![1, 2]);

        let labels = ["Chrome Safe Storage Control".to_string(), "Other Safe Storage".to_string()];
        assert_eq!(candidate_indexes(&labels, "Chrome Safe Storage"), vec![1]);
    }

    #[test]
    fn excludes_control_and_empty_secret_candidates() {
        let labels = ["Chrome Safe Storage Control".to_string()];
        assert_eq!(candidate_indexes(&labels, "Chrome Safe Storage"), Vec::<usize>::new());
        assert!(is_control_label("Chrome Safe Storage Control"));
        assert!(!is_control_label("Chrome Safe Storage"));
    }

    #[test]
    fn with_read_timeout_returns_ok_or_timeout() {
        assert_eq!(with_read_timeout(Duration::from_secs(1), || Ok(42)), Ok(42));

        let started = Instant::now();
        let result = with_read_timeout(Duration::from_millis(20), || {
            thread::sleep(Duration::from_millis(200));
            Ok(())
        });
        assert_eq!(result, Err(KeychainError::Timeout));
        assert!(started.elapsed() < Duration::from_millis(150));
    }

    #[test]
    fn sanitizes_and_truncates_error_detail() {
        let raw = format!("boom\n\t{}", "x".repeat(MAX_ERROR_LEN + 20));
        let sanitized = sanitize_error(&raw);
        assert!(!sanitized.contains('\n') && !sanitized.contains('\t'), "{sanitized}");
        assert!(sanitized.ends_with('…'), "{sanitized}");
        assert!(sanitized.chars().count() <= MAX_ERROR_LEN + 1);
    }
}
