//! 托管 agentcookie 二进制：下载、sha256 校验、macOS 签名校验与 `abx agentcookie` 透传。

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

use abx_core::config::{CookieSyncMode, NodeConfig};
use abx_core::paths::Paths;

use crate::cookie_sync::{CookieSourceState, CookieSourceStateKind};
use crate::system::System;

/// 固定托管的 agentcookie 版本（可用环境变量 `ABX_AGENTCOOKIE` 直接指向已有二进制）。
pub const AGENTCOOKIE_VERSION: &str = "v1.11.0";
/// GitHub Releases 下载基址。
pub const RELEASE_BASE: &str = "https://github.com/mvanhorn/agentcookie/releases/download";
/// 校验和文件名。
pub const CHECKSUMS_FILE: &str = "checksums.txt";

/// 托管二进制路径：`<data_dir>/bin/agentcookie-<version>`。
#[must_use]
pub fn managed_binary_path(paths: &Paths) -> PathBuf {
    paths.bin_dir().join(format!("agentcookie-{AGENTCOOKIE_VERSION}"))
}

/// 按平台与架构映射 GitHub Release asset 名（官方 Release 为 `.tar.gz` 压缩包）。
#[must_use]
pub fn asset_name_for(os: &str, arch: &str) -> Option<String> {
    let suffix = match (os, arch) {
        ("linux", "x86_64") => "linux_amd64",
        ("linux", "aarch64") => "linux_arm64",
        ("macos", "aarch64" | "x86_64") => "darwin_universal",
        _ => return None,
    };
    Some(format!("agentcookie_{}_{suffix}.tar.gz", AGENTCOOKIE_VERSION.trim_start_matches('v')))
}

/// 当前平台的 asset 名（不支持的平台返回 `None`，可用 `ABX_AGENTCOOKIE_ASSET` 覆盖）。
#[must_use]
pub fn current_asset_name() -> Option<String> {
    asset_name_for(std::env::consts::OS, std::env::consts::ARCH)
}

fn is_tar_gz_asset(asset: &str) -> bool {
    let lower = asset.to_ascii_lowercase();
    lower.ends_with(".tar.gz") || Path::new(&lower).extension().is_some_and(|ext| ext == "tgz")
}

fn find_extracted_binary(root: &Path) -> Result<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    let mut candidates = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)
            .with_context(|| format!("读取解压目录失败: {}", dir.display()))?
        {
            let entry = entry.context("读取解压目录条目失败")?;
            let file_type = entry.file_type().context("读取解压条目类型失败")?;
            let path = entry.path();
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() && entry.file_name().to_str() == Some("agentcookie") {
                candidates.push(path);
            }
        }
    }
    match candidates.len() {
        0 => bail!("agentcookie 归档中未找到 agentcookie 二进制"),
        1 => Ok(candidates.remove(0)),
        _ => bail!("agentcookie 归档中找到多个 agentcookie 二进制"),
    }
}

/// 构造下载 URL：`mirror` 存在时替换整个 release 版本目录（`<mirror>/<file>`）。
#[must_use]
pub fn release_url(mirror: Option<&str>, file: &str) -> String {
    match mirror.filter(|m| !m.is_empty()) {
        Some(mirror) => format!("{}/{}", mirror.trim_end_matches('/'), file),
        None => format!("{RELEASE_BASE}/{AGENTCOOKIE_VERSION}/{file}"),
    }
}

/// 从 checksums 文本中提取指定文件的 sha256（小写十六进制）。
///
/// 兼容 `hash  filename`、`hash *filename`、`hash filename` 以及 BSD 风格的
/// `SHA256 (filename) = hash`。
#[must_use]
pub fn parse_checksums(text: &str, filename: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((_, rest)) = line.split_once('(') {
            if let Some((name_part, hash_part)) = rest.split_once(')')
                && name_part.trim() == filename
                && let Some(hash) = hash_part.trim().strip_prefix('=')
            {
                let hash = hash.trim();
                if is_hex_sha256(hash) {
                    return Some(hash.to_ascii_lowercase());
                }
            }
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let name = name.trim_start_matches('*');
        if name == filename && is_hex_sha256(hash) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn is_hex_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 计算文件内容的小写十六进制 sha256。
///
/// # Errors
///
/// 读取文件失败时返回错误。
pub fn sha256_hex_file(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("读取文件失败: {}", path.display()))?;
    Ok(sha256_hex(&bytes))
}

/// 计算字节串的小写十六进制 sha256。
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 校验文件的 sha256；不匹配时返回错误（不打印文件内容）。
///
/// # Errors
///
/// 读取文件失败或校验和不匹配时返回错误。
pub fn verify_sha256_file(path: &Path, expected_hex: &str) -> Result<()> {
    let actual = sha256_hex_file(path)?;
    if actual.eq_ignore_ascii_case(expected_hex.trim()) {
        Ok(())
    } else {
        Err(anyhow!("sha256 校验失败：{} 期望 {expected_hex}，实际 {actual}", path.display()))
    }
}

/// 下载器抽象：真实实现用系统 `curl`（避免引入 TLS 依赖），测试可 mock。
pub trait Downloader {
    /// 下载文本内容（用于 `checksums.txt`）。
    ///
    /// # Errors
    ///
    /// 下载失败或响应非 UTF-8 时返回错误。
    fn fetch_text(&self, url: &str) -> Result<String>;

    /// 下载到指定本地文件。
    ///
    /// # Errors
    ///
    /// 下载失败时返回错误。
    fn download(&self, url: &str, dest: &Path) -> Result<()>;
}

/// 使用系统 `curl` 的下载器。
#[derive(Debug, Clone, Copy, Default)]
pub struct CurlDownloader;

impl Downloader for CurlDownloader {
    fn fetch_text(&self, url: &str) -> Result<String> {
        let output = Command::new("curl")
            .args(["-fsSL", "--retry", "3", "--connect-timeout", "15", url])
            .output()
            .context("执行 curl 失败（请确认已安装 curl）")?;
        if !output.status.success() {
            bail!(
                "下载失败（curl 退出码 {:?}）: {url}：{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        String::from_utf8(output.stdout).context("下载内容不是 UTF-8 文本")
    }

    fn download(&self, url: &str, dest: &Path) -> Result<()> {
        let dest_str = dest.to_string_lossy().into_owned();
        let output = Command::new("curl")
            .args(["-fsSL", "--retry", "3", "--connect-timeout", "15", "-o", &dest_str, url])
            .output()
            .context("执行 curl 失败（请确认已安装 curl）")?;
        if !output.status.success() {
            bail!(
                "下载失败（curl 退出码 {:?}）: {url}：{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(())
    }
}

/// 从下载器安装托管二进制（校验 sha256，可选 codesign 校验），返回安装后的路径。
///
/// 目标路径已存在时幂等返回；校验失败会清理临时文件并拒绝落盘。
///
/// # Errors
///
/// 平台不支持、下载失败、checksums 缺少条目、sha256/签名校验失败或写入失败时返回错误。
pub fn install_from_downloader(
    paths: &Paths,
    downloader: &dyn Downloader,
    mirror: Option<&str>,
    asset: &str,
    verify_codesign: bool,
    codesign: &dyn Fn(&Path) -> Result<()>,
) -> Result<PathBuf> {
    let target = managed_binary_path(paths);
    if target.is_file() {
        return Ok(target);
    }
    let bin_dir = paths.bin_dir();
    std::fs::create_dir_all(&bin_dir)
        .with_context(|| format!("创建目录失败: {}", bin_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&bin_dir, std::fs::Permissions::from_mode(0o700));
    }
    let checksums_url = release_url(mirror, CHECKSUMS_FILE);
    let checksums = downloader
        .fetch_text(&checksums_url)
        .with_context(|| format!("获取校验和失败: {checksums_url}"))?;
    let expected = parse_checksums(&checksums, asset)
        .ok_or_else(|| anyhow!("{CHECKSUMS_FILE} 中未找到 {asset} 的校验和"))?;
    let asset_url = release_url(mirror, asset);
    let tmp = bin_dir.join(format!(".{asset}.download.{}", std::process::id()));
    let extract_dir = bin_dir.join(format!(".{asset}.extract.{}", std::process::id()));
    let result = (|| -> Result<()> {
        downloader.download(&asset_url, &tmp)?;
        verify_sha256_file(&tmp, &expected)?;
        let binary_tmp = if is_tar_gz_asset(asset) {
            let _ = std::fs::remove_dir_all(&extract_dir);
            std::fs::create_dir_all(&extract_dir)
                .with_context(|| format!("创建解压目录失败: {}", extract_dir.display()))?;
            let out = Command::new("tar")
                .args(["-xzf", &tmp.to_string_lossy(), "-C", &extract_dir.to_string_lossy()])
                .output()
                .context("执行 tar 解压 agentcookie 归档失败")?;
            if !out.status.success() {
                bail!("解压 agentcookie 归档失败: {}", String::from_utf8_lossy(&out.stderr).trim());
            }
            find_extracted_binary(&extract_dir)?
        } else {
            tmp.clone()
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary_tmp, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("设置可执行权限失败: {}", binary_tmp.display()))?;
        }
        if binary_tmp != tmp {
            let stage_binary = bin_dir.join(format!(".agentcookie.binary.{}", std::process::id()));
            let _ = std::fs::remove_file(&stage_binary);
            std::fs::rename(&binary_tmp, &stage_binary)
                .with_context(|| format!("暂存解压二进制失败: {}", binary_tmp.display()))?;
            std::fs::rename(&stage_binary, &tmp)
                .with_context(|| format!("移动到临时校验路径失败: {}", tmp.display()))?;
        }
        if verify_codesign {
            codesign(&tmp).context("macOS 代码签名校验失败")?;
        }
        std::fs::rename(&tmp, &target)
            .with_context(|| format!("安装到 {} 失败", target.display()))?;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&extract_dir);
    if let Err(err) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(target)
}

/// 解析已有的 agentcookie 二进制：`ABX_AGENTCOOKIE`（存在即用）→ 托管路径。
#[must_use]
pub fn resolve_binary(
    paths: &Paths,
    get_env: &dyn Fn(&str) -> Option<String>,
    sys: &dyn System,
) -> Option<PathBuf> {
    if let Some(explicit) = get_env("ABX_AGENTCOOKIE").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(explicit);
        if sys.exists(&candidate) {
            return Some(candidate);
        }
    }
    let managed = managed_binary_path(paths);
    if sys.exists(&managed) {
        return Some(managed);
    }
    None
}

/// 确保托管二进制可用：已存在则直接返回，否则下载并校验。
///
/// # Errors
///
/// 平台不受支持、下载或校验失败时返回错误。
pub fn ensure_installed(
    paths: &Paths,
    sys: &dyn System,
    downloader: &dyn Downloader,
    get_env: &dyn Fn(&str) -> Option<String>,
) -> Result<PathBuf> {
    if let Some(existing) = resolve_binary(paths, get_env, sys) {
        return Ok(existing);
    }
    let asset = match get_env("ABX_AGENTCOOKIE_ASSET").filter(|v| !v.is_empty()) {
        Some(custom) => custom,
        None => current_asset_name().ok_or_else(|| {
            anyhow!(
                "当前平台（{} {}）没有预置的 agentcookie 构建；请设置 ABX_AGENTCOOKIE 或 ABX_AGENTCOOKIE_ASSET",
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        })?,
    };
    let mirror = get_env("ABX_AGENTCOOKIE_MIRROR");
    let verify_codesign = cfg!(target_os = "macos");
    let codesign = |path: &Path| -> Result<()> {
        let path_str = path.to_string_lossy().into_owned();
        let out = sys.run("codesign", &["--verify", "--deep", "--strict", &path_str])?;
        if !out.success {
            bail!("codesign 校验失败: {}", out.stderr.trim());
        }
        Ok(())
    };
    install_from_downloader(
        paths,
        downloader,
        mirror.as_deref(),
        &asset,
        verify_codesign,
        &codesign,
    )
}

/// `abx agentcookie <args...>`：把参数、stdio 与退出码原样透传给托管的 agentcookie。
///
/// 找不到二进制时打印安装提示并返回退出码 127。
#[must_use]
pub fn proxy_args_exit_code(
    paths: &Paths,
    args: &[String],
    get_env: &dyn Fn(&str) -> Option<String>,
) -> u8 {
    let real = crate::system::RealSystem;
    let Some(binary) = resolve_binary(paths, get_env, &real) else {
        eprintln!(
            "abx agentcookie: 未找到托管的 agentcookie 二进制（期望位于 {}）。\n\
请先运行 `abx init` 下载安装，或设置 ABX_AGENTCOOKIE 指向已有的 agentcookie 可执行文件。",
            managed_binary_path(paths).display()
        );
        return 127;
    };
    let status = Command::new(&binary).args(args).status();
    match status {
        Ok(status) => exit_code_of(status),
        Err(err) => {
            eprintln!("abx agentcookie: 启动 {} 失败: {err}", binary.display());
            if err.kind() == std::io::ErrorKind::NotFound { 127 } else { 1 }
        }
    }
}

fn exit_code_of(status: std::process::ExitStatus) -> u8 {
    if let Some(code) = status.code() {
        return u8::try_from(code).unwrap_or(if code < 0 { 1 } else { 255 });
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return u8::try_from(signal.saturating_add(128)).unwrap_or(1);
        }
    }
    1
}

/// 是否需要在首次启用 cookie 出站目标前自动触发一次 macOS 钥匙串授权。
///
/// 仅 source 节点且修改后确实存在 `enabled && send_cookie` 目标时触发；已有成功记录或
/// 普通导出错误不重复弹授权。状态文件缺失或上次为 `needs_authorization` 时返回 true。
#[must_use]
pub fn cookie_source_needs_setup(node: &NodeConfig, state: Option<&CookieSourceState>) -> bool {
    if node.cookie_sync != CookieSyncMode::Source {
        return false;
    }
    if !node.peers.iter().any(|peer| peer.enabled && peer.send_cookie) {
        return false;
    }
    matches!(
        state.map(|state| state.status),
        None | Some(CookieSourceStateKind::NeedsAuthorization)
    )
}

/// 一次性完成 macOS 钥匙串授权并验证导出，成功后写回 `ok` 状态解除后台暂停。
///
/// 必须在交互终端执行（或由调用方通过环境变量提供密码），以便 agentcookie 的
/// `wizard set-keychain-access` 能完成一次登录密码授权；后台守护进程不应调用此函数。
#[must_use]
pub fn setup_keychain_exit_code(paths: &Paths, get_env: &dyn Fn(&str) -> Option<String>) -> u8 {
    let real = crate::system::RealSystem;
    let Some(binary) = resolve_binary(paths, get_env, &real) else {
        eprintln!(
            "abx agentcookie setup: 未找到托管的 agentcookie 二进制（期望位于 {}）。\n\
请先运行 `abx init` 下载安装，或设置 ABX_AGENTCOOKIE 指向已有的 agentcookie 可执行文件。",
            managed_binary_path(paths).display()
        );
        return 127;
    };
    let config_dir = paths.home.join(".config/agentcookie");
    if let Err(err) = std::fs::create_dir_all(&config_dir) {
        eprintln!("abx agentcookie setup: 创建配置目录失败（{}）: {err}", config_dir.display());
        return 1;
    }
    let status = Command::new(&binary)
        .arg("--config-dir")
        .arg(&config_dir)
        .args(["wizard", "set-keychain-access"])
        .status();
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => {
            eprintln!(
                "abx agentcookie setup: 钥匙串授权命令未完成（退出码 {:?}）；后台导出仍保持暂停",
                status.code()
            );
            return exit_code_of(status);
        }
        Err(err) => {
            eprintln!("abx agentcookie setup: 启动 {} 失败: {err}", binary.display());
            return if err.kind() == std::io::ErrorKind::NotFound { 127 } else { 1 };
        }
    }
    match crate::cookie_sync::export_local_cookies_blocking(&paths.home) {
        Ok(cookies) => {
            if let Err(err) = crate::cookie_sync::record_cookie_source_success(&paths.cache_dir) {
                eprintln!("abx agentcookie setup: 导出验证成功，但写入授权状态失败: {err:#}");
                return 1;
            }
            println!(
                "abx agentcookie setup: 钥匙串授权成功，已验证可读取 {} 条本机 Chrome Cookie；后台导出会自动恢复。",
                cookies.len()
            );
            0
        }
        Err(err) => {
            eprintln!("abx agentcookie setup: 授权命令已执行，但导出验证失败: {err:#}");
            eprintln!("提示: 请在 macOS 终端交互执行并按提示输入登录密码；后台导出仍保持暂停。");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct MockDownloader {
        checksums: String,
        asset_body: Vec<u8>,
        fetched_text_urls: RefCell<Vec<String>>,
        downloaded_urls: RefCell<Vec<String>>,
    }

    impl MockDownloader {
        fn new(checksums: &str, body: &[u8]) -> Self {
            Self {
                checksums: checksums.to_string(),
                asset_body: body.to_vec(),
                fetched_text_urls: RefCell::new(Vec::new()),
                downloaded_urls: RefCell::new(Vec::new()),
            }
        }
    }

    impl Downloader for MockDownloader {
        fn fetch_text(&self, url: &str) -> Result<String> {
            self.fetched_text_urls.borrow_mut().push(url.to_string());
            Ok(self.checksums.clone())
        }

        fn download(&self, url: &str, dest: &Path) -> Result<()> {
            self.downloaded_urls.borrow_mut().push(url.to_string());
            std::fs::write(dest, &self.asset_body).context("写入 mock 文件失败")
        }
    }

    fn paths_in(home: &Path) -> Paths {
        Paths::resolve(home, |_| None)
    }

    #[test]
    fn asset_names_cover_primary_platforms() {
        assert_eq!(
            asset_name_for("linux", "x86_64").as_deref(),
            Some("agentcookie_1.11.0_linux_amd64.tar.gz")
        );
        assert_eq!(
            asset_name_for("macos", "aarch64").as_deref(),
            Some("agentcookie_1.11.0_darwin_universal.tar.gz")
        );
        assert_eq!(
            asset_name_for("macos", "x86_64").as_deref(),
            Some("agentcookie_1.11.0_darwin_universal.tar.gz")
        );
        assert_eq!(asset_name_for("windows", "x86_64"), None);
    }

    #[test]
    fn release_url_default_and_mirror() {
        assert_eq!(
            release_url(None, "checksums.txt"),
            "https://github.com/mvanhorn/agentcookie/releases/download/v1.11.0/checksums.txt"
        );
        assert_eq!(
            release_url(Some("https://mirror.example/agentcookie/"), "agentcookie-linux-amd64"),
            "https://mirror.example/agentcookie/agentcookie-linux-amd64"
        );
        assert_eq!(release_url(Some(""), "x"), format!("{RELEASE_BASE}/{AGENTCOOKIE_VERSION}/x"));
    }

    #[test]
    fn parses_checksums_in_common_formats() {
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let text = format!(
            "# comment\n{hash}  agentcookie-linux-amd64\n{hash} *agentcookie-darwin-arm64\n"
        );
        assert_eq!(parse_checksums(&text, "agentcookie-linux-amd64").as_deref(), Some(hash));
        assert_eq!(parse_checksums(&text, "agentcookie-darwin-arm64").as_deref(), Some(hash));
        assert_eq!(parse_checksums(&text, "missing"), None);
        let bsd = format!("SHA256 (agentcookie-linux-amd64) = {}\n", hash.to_uppercase());
        assert_eq!(parse_checksums(&bsd, "agentcookie-linux-amd64").as_deref(), Some(hash));
        assert_eq!(
            parse_checksums("not a hash agentcookie-linux-amd64", "agentcookie-linux-amd64"),
            None
        );
    }

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn install_downloads_verifies_and_is_idempotent() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        let body = b"#!/bin/sh\necho fake\nexit 0\n";
        let checksums = format!("{}  agentcookie-linux-amd64\n", sha256_hex(body));
        let downloader = MockDownloader::new(&checksums, body);
        let codesign_calls = RefCell::new(0);
        let codesign = |_p: &Path| -> Result<()> {
            *codesign_calls.borrow_mut() += 1;
            Ok(())
        };
        let target = install_from_downloader(
            &paths,
            &downloader,
            Some("https://mirror.test/v1.11.0"),
            "agentcookie-linux-amd64",
            true,
            &codesign,
        )
        .unwrap();
        assert_eq!(target, managed_binary_path(&paths));
        assert_eq!(std::fs::read(&target).unwrap(), body);
        assert_eq!(*codesign_calls.borrow(), 1);
        assert_eq!(
            downloader.downloaded_urls.borrow().as_slice(),
            ["https://mirror.test/v1.11.0/agentcookie-linux-amd64"]
        );
        assert_eq!(
            downloader.fetched_text_urls.borrow().as_slice(),
            ["https://mirror.test/v1.11.0/checksums.txt"]
        );
        // 幂等：再次调用不再下载
        let calls_before = downloader.downloaded_urls.borrow().len();
        let again = install_from_downloader(
            &paths,
            &downloader,
            None,
            "agentcookie-linux-amd64",
            false,
            &codesign,
        )
        .unwrap();
        assert_eq!(again, target);
        assert_eq!(downloader.downloaded_urls.borrow().len(), calls_before);
    }

    #[test]
    fn install_rejects_sha_mismatch_and_cleans_up() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        let body = b"malicious payload";
        let wrong = "0".repeat(64);
        let checksums = format!("{wrong}  agentcookie-linux-amd64\n");
        let downloader = MockDownloader::new(&checksums, body);
        let codesign = |_p: &Path| -> Result<()> { Ok(()) };
        let err = install_from_downloader(
            &paths,
            &downloader,
            None,
            "agentcookie-linux-amd64",
            false,
            &codesign,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("sha256 校验失败"), "{err:#}");
        assert!(!managed_binary_path(&paths).exists());
        let leftovers: Vec<String> = std::fs::read_dir(paths.bin_dir())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn install_rejects_missing_checksum_and_codesign_failure() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        let body = b"body";
        let downloader = MockDownloader::new("", body);
        let ok_sign = |_p: &Path| -> Result<()> { Ok(()) };
        let err = install_from_downloader(
            &paths,
            &downloader,
            None,
            "agentcookie-linux-amd64",
            false,
            &ok_sign,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("未找到"), "{err:#}");

        let checksums = format!("{}  agentcookie-linux-amd64\n", sha256_hex(body));
        let downloader = MockDownloader::new(&checksums, body);
        let bad_sign = |_p: &Path| -> Result<()> { Err(anyhow!("签名无效")) };
        let err = install_from_downloader(
            &paths,
            &downloader,
            None,
            "agentcookie-linux-amd64",
            true,
            &bad_sign,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("签名"), "{err:#}");
        assert!(!managed_binary_path(&paths).exists());
    }

    #[test]
    fn resolve_binary_prefers_env_override() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        let sys = crate::system::RealSystem;
        assert_eq!(resolve_binary(&paths, &|_| None, &sys), None);
        std::fs::create_dir_all(paths.bin_dir()).unwrap();
        let managed = managed_binary_path(&paths);
        std::fs::write(&managed, b"x").unwrap();
        assert_eq!(resolve_binary(&paths, &|_| None, &sys), Some(managed.clone()));
        let override_path = home.path().join("custom-agentcookie");
        std::fs::write(&override_path, b"x").unwrap();
        let env_value = override_path.to_string_lossy().into_owned();
        let resolved =
            resolve_binary(&paths, &|k| (k == "ABX_AGENTCOOKIE").then(|| env_value.clone()), &sys);
        assert_eq!(resolved, Some(override_path));
    }

    #[test]
    fn proxy_missing_binary_returns_127() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        assert_eq!(proxy_args_exit_code(&paths, &["--version".to_string()], &|_| None), 127);
    }

    #[cfg(unix)]
    #[test]
    fn install_extracts_tar_gz_and_verifies_extracted_binary() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        let build = home.path().join("build/agentcookie_1.11.0_linux_amd64");
        std::fs::create_dir_all(&build).unwrap();
        let script = b"#!/bin/sh\necho fake\nexit 0\n";
        std::fs::write(build.join("agentcookie"), script).unwrap();
        std::fs::write(build.join("README.md"), b"docs").unwrap();
        let archive = home.path().join("agentcookie_1.11.0_linux_amd64.tar.gz");
        let status = Command::new("tar")
            .args([
                "-czf",
                &archive.to_string_lossy(),
                "-C",
                &home.path().join("build").to_string_lossy(),
                "agentcookie_1.11.0_linux_amd64",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        let body = std::fs::read(&archive).unwrap();
        let asset = "agentcookie_1.11.0_linux_amd64.tar.gz";
        let checksums = format!("{}  {asset}\n", sha256_hex(&body));
        let downloader = MockDownloader::new(&checksums, &body);
        let codesign_calls = RefCell::new(0);
        let codesign = |p: &Path| -> Result<()> {
            assert!(std::fs::read(p).unwrap().starts_with(b"#!/bin/sh"));
            *codesign_calls.borrow_mut() += 1;
            Ok(())
        };
        let target = install_from_downloader(
            &paths,
            &downloader,
            Some("https://mirror.test/v1.11.0"),
            asset,
            true,
            &codesign,
        )
        .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), script);
        assert_eq!(*codesign_calls.borrow(), 1);
        let leftovers: Vec<String> = std::fs::read_dir(paths.bin_dir())
            .unwrap()
            .filter_map(std::result::Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, vec!["agentcookie-v1.11.0"]);
    }

    #[cfg(unix)]
    #[test]
    fn proxy_passes_through_exit_code() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        std::fs::create_dir_all(paths.bin_dir()).unwrap();
        let managed = managed_binary_path(&paths);
        std::fs::write(&managed, "#!/bin/sh\nexit 5\n").unwrap();
        std::fs::set_permissions(&managed, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(proxy_args_exit_code(&paths, &[], &|_| None), 5);
    }

    fn source_node_with_peer(enabled: bool, send_cookie: bool) -> NodeConfig {
        NodeConfig {
            cookie_sync: CookieSyncMode::Source,
            peers: vec![abx_core::config::NodePeer {
                name: "win11".into(),
                hub: "u-win11".into(),
                node_id: "hub".into(),
                node_uid: "u-win11".into(),
                enabled,
                send_cookie,
                allow_chrome: false,
            }],
            ..NodeConfig::default()
        }
    }

    fn source_state(status: CookieSourceStateKind) -> CookieSourceState {
        CookieSourceState {
            status,
            updated_at: 1,
            last_success_at: None,
            last_error: None,
            hint: None,
        }
    }

    #[test]
    fn cookie_source_setup_needed_only_for_first_enabled_send_target() {
        let enabled = source_node_with_peer(true, true);
        assert!(cookie_source_needs_setup(&enabled, None));
        assert!(cookie_source_needs_setup(
            &enabled,
            Some(&source_state(CookieSourceStateKind::NeedsAuthorization))
        ));
        assert!(!cookie_source_needs_setup(
            &enabled,
            Some(&source_state(CookieSourceStateKind::Ok))
        ));
        assert!(!cookie_source_needs_setup(
            &enabled,
            Some(&source_state(CookieSourceStateKind::Error))
        ));

        let send_off = source_node_with_peer(true, false);
        assert!(!cookie_source_needs_setup(&send_off, None));
        let disabled = source_node_with_peer(false, true);
        assert!(!cookie_source_needs_setup(&disabled, None));

        let sink =
            NodeConfig { cookie_sync: CookieSyncMode::Sink, ..source_node_with_peer(true, true) };
        assert!(!cookie_source_needs_setup(&sink, None));
    }
}
