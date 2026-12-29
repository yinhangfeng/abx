//! macOS/Linux Chrome Cookie 解密：PBKDF2-HMAC-SHA1 派生密钥、AES-128-CBC 解密与
//! Chrome 127+ host-bound 前缀剥离。
//!
//! macOS 的 `v10` 使用钥匙串密码与 1003 次 PBKDF2 迭代；Linux 的 `v10` 使用
//! `peanuts`、`v11` 使用系统 keyring 中的 Safe Storage 密钥，二者均为 1 次迭代。

use aes::Aes128;
use cbc::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use pbkdf2::pbkdf2_hmac;
use sha1::Sha1;
use sha2::{Digest, Sha256};

#[cfg(test)]
use cbc::cipher::BlockEncryptMut;

use super::ChromePlatform;

const SALT: &[u8] = b"saltysalt";
const MACOS_ITERATIONS: u32 = 1003;
const LINUX_ITERATIONS: u32 = 1;
const KEY_LEN: usize = 16;
const IV: [u8; 16] = [0x20; 16];
/// Linux Chrome basic password store（无可用 keyring）下 `v10` 使用的固定密码。
pub(crate) const LINUX_V10_PASSWORD: &[u8] = b"peanuts";
pub(crate) const V10_PREFIX: &[u8] = b"v10";
pub(crate) const V11_PREFIX: &[u8] = b"v11";
const HOST_BOUND_PREFIX_LEN: usize = 32;

/// Chrome Cookie 的加密前缀。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CookiePrefix {
    /// macOS 钥匙串 / Linux basic store（`peanuts`）使用的 `v10`。
    V10,
    /// Linux 系统 keyring 使用的 `v11`。
    V11,
}

impl CookiePrefix {
    const fn bytes(self) -> &'static [u8] {
        match self {
            Self::V10 => V10_PREFIX,
            Self::V11 => V11_PREFIX,
        }
    }
}

/// Chrome Cookie 解密错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    /// 密文不是当前平台受支持的 `v10`/`v11` 格式。
    #[error("不支持的 Chrome Cookie 加密前缀（macOS 仅支持 v10，Linux 支持 v10/v11）")]
    UnsupportedPrefix,
    /// 密文长度非法（空或不是 AES 块大小整数倍）。
    #[error("Chrome Cookie 密文长度非法")]
    InvalidLength,
    /// AES-CBC 解密或 PKCS#7 去填充失败。
    #[error("Chrome Cookie 密文解密失败")]
    Decrypt,
}

/// 解析密文前缀；未知格式返回 `None`。
pub(crate) fn cookie_prefix(encrypted: &[u8]) -> Option<CookiePrefix> {
    if encrypted.starts_with(V10_PREFIX) {
        Some(CookiePrefix::V10)
    } else if encrypted.starts_with(V11_PREFIX) {
        Some(CookiePrefix::V11)
    } else {
        None
    }
}

/// 根据 Chrome Safe Storage 密码/密钥材料按平台派生 AES-128 密钥。
#[must_use]
pub fn derive_key(password: impl AsRef<[u8]>, platform: ChromePlatform) -> [u8; KEY_LEN] {
    let iterations = match platform {
        ChromePlatform::MacOs => MACOS_ITERATIONS,
        ChromePlatform::Linux => LINUX_ITERATIONS,
    };
    let mut key = [0u8; KEY_LEN];
    pbkdf2_hmac::<Sha1>(password.as_ref(), SALT, iterations, &mut key);
    key
}

/// 解密一条 Chrome Cookie 值，并剥离可选的 host-bound 前缀。
///
/// macOS 仅接受 `v10`；Linux 同时接受 `v10` 与 `v11`，调用方需按前缀选择对应密钥。
///
/// # Errors
///
/// 密文前缀/长度非法、AES-CBC 解密失败或 PKCS#7 填充无效时返回错误。
pub fn decrypt_cookie_value(
    platform: ChromePlatform,
    key: &[u8; KEY_LEN],
    encrypted: &[u8],
    host_key: &str,
) -> Result<String, CryptoError> {
    let prefix = cookie_prefix(encrypted).ok_or(CryptoError::UnsupportedPrefix)?;
    if platform == ChromePlatform::MacOs && prefix != CookiePrefix::V10 {
        return Err(CryptoError::UnsupportedPrefix);
    }
    let body = encoded_body(encrypted, prefix);
    if body.is_empty() || !body.len().is_multiple_of(16) {
        return Err(CryptoError::InvalidLength);
    }
    let mut buf = body.to_vec();
    let decryptor =
        cbc::Decryptor::<Aes128>::new_from_slices(key, &IV).map_err(|_| CryptoError::Decrypt)?;
    let plain =
        decryptor.decrypt_padded_mut::<Pkcs7>(&mut buf).map_err(|_| CryptoError::Decrypt)?;
    let plain = strip_host_bound_prefix(plain, host_key);
    Ok(String::from_utf8_lossy(plain).into_owned())
}

fn encoded_body(encrypted: &[u8], prefix: CookiePrefix) -> &[u8] {
    encrypted.get(prefix.bytes().len()..).unwrap_or_default()
}

/// Chrome 127+ 会在明文前附加 32 字节 `SHA-256(host_key)`；仅精确匹配时剥离。
fn strip_host_bound_prefix<'a>(plain: &'a [u8], host_key: &str) -> &'a [u8] {
    if plain.len() >= HOST_BOUND_PREFIX_LEN {
        let digest = Sha256::digest(host_key.as_bytes());
        if plain[..HOST_BOUND_PREFIX_LEN] == digest[..] {
            return &plain[HOST_BOUND_PREFIX_LEN..];
        }
    }
    plain
}

/// 测试用加密：按指定前缀生成密文；`host_key` 为 `Some` 时附加 host-bound 前缀。
#[cfg(test)]
pub(crate) fn encrypt_with_prefix(
    prefix: CookiePrefix,
    key: &[u8; KEY_LEN],
    value: &[u8],
    host_key: Option<&str>,
) -> Vec<u8> {
    let mut plain = Vec::new();
    if let Some(host) = host_key {
        plain.extend_from_slice(&Sha256::digest(host.as_bytes()));
    }
    plain.extend_from_slice(value);
    let plain_len = plain.len();
    let mut buf = vec![0u8; plain_len + 16];
    buf[..plain_len].copy_from_slice(&plain);
    let encryptor = cbc::Encryptor::<Aes128>::new_from_slices(key, &IV).unwrap();
    let ciphertext = encryptor.encrypt_padded_mut::<Pkcs7>(&mut buf, plain_len).unwrap();
    let mut out = prefix.bytes().to_vec();
    out.extend_from_slice(ciphertext);
    out
}

/// 测试用加密：生成 `v10` 密文。
#[cfg(test)]
pub(crate) fn encrypt_v10(key: &[u8; KEY_LEN], value: &[u8], host_key: Option<&str>) -> Vec<u8> {
    encrypt_with_prefix(CookiePrefix::V10, key, value, host_key)
}

/// 测试用加密：生成 `v11` 密文。
#[cfg(test)]
pub(crate) fn encrypt_v11(key: &[u8; KEY_LEN], value: &[u8], host_key: Option<&str>) -> Vec<u8> {
    encrypt_with_prefix(CookiePrefix::V11, key, value, host_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY_HEX: &str = "d9a09d499b4e1b7461f28e67972c6dbd";
    const LINUX_PEANUTS_KEY_HEX: &str = "fd621fe5a2b402539dfa147ca9272778";
    const TEST_CIPHER_HEX: &str = "6dca7d6b5cbca13a61d36f60543066a6";

    fn hex_to_bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|idx| u8::from_str_radix(&hex[idx..idx + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn derive_key_matches_pbkdf2_sha1_vectors() {
        let mac = derive_key("peanuts", ChromePlatform::MacOs);
        assert_eq!(mac.to_vec(), hex_to_bytes(TEST_KEY_HEX));
        assert_ne!(derive_key("other", ChromePlatform::MacOs), mac);

        let linux = derive_key("peanuts", ChromePlatform::Linux);
        assert_eq!(linux.to_vec(), hex_to_bytes(LINUX_PEANUTS_KEY_HEX));
        assert_ne!(derive_key("other", ChromePlatform::Linux), linux);
        assert_ne!(linux, mac, "Linux 1 次迭代应与 macOS 1003 次迭代不同");
    }

    #[test]
    fn decrypts_fixed_macos_v10_vector() {
        let key = derive_key("peanuts", ChromePlatform::MacOs);
        let mut encrypted = b"v10".to_vec();
        encrypted.extend_from_slice(&hex_to_bytes(TEST_CIPHER_HEX));
        let value =
            decrypt_cookie_value(ChromePlatform::MacOs, &key, &encrypted, ".example.com").unwrap();
        assert_eq!(value, "hello-cookie");
    }

    #[test]
    fn linux_roundtrips_v10_and_v11() {
        let v10_key = derive_key(LINUX_V10_PASSWORD, ChromePlatform::Linux);
        let v10 = encrypt_v10(&v10_key, b"linux-v10", Some(".example.com"));
        assert_eq!(
            decrypt_cookie_value(ChromePlatform::Linux, &v10_key, &v10, ".example.com").unwrap(),
            "linux-v10"
        );

        let v11_key = derive_key(b"keyring-secret", ChromePlatform::Linux);
        let v11 = encrypt_v11(&v11_key, b"linux-v11", None);
        assert_eq!(
            decrypt_cookie_value(ChromePlatform::Linux, &v11_key, &v11, ".example.com").unwrap(),
            "linux-v11"
        );
    }

    #[test]
    fn platform_prefix_policy_is_enforced() {
        let key = derive_key("test-password", ChromePlatform::Linux);
        let v11 = encrypt_v11(&key, b"cookie-value", None);
        assert_eq!(
            decrypt_cookie_value(ChromePlatform::MacOs, &key, &v11, ".example.com"),
            Err(CryptoError::UnsupportedPrefix)
        );
        assert_eq!(
            decrypt_cookie_value(ChromePlatform::Linux, &key, &v11, ".example.com").unwrap(),
            "cookie-value"
        );
    }

    #[test]
    fn roundtrips_with_and_without_host_bound_prefix() {
        let key = derive_key("test-password", ChromePlatform::MacOs);
        let plain = encrypt_v10(&key, b"cookie-value", None);
        assert_eq!(
            decrypt_cookie_value(ChromePlatform::MacOs, &key, &plain, ".example.com").unwrap(),
            "cookie-value"
        );

        let bound = encrypt_v10(&key, b"bound-value", Some(".example.com"));
        assert_eq!(
            decrypt_cookie_value(ChromePlatform::MacOs, &key, &bound, ".example.com").unwrap(),
            "bound-value"
        );
        // host 不匹配时前缀不剥离，原样返回（不破坏旧数据）。
        let mismatched =
            decrypt_cookie_value(ChromePlatform::MacOs, &key, &bound, ".other.com").unwrap();
        assert_ne!(mismatched, "bound-value");
        assert!(mismatched.ends_with("bound-value"));
        assert!(mismatched.chars().count() > "bound-value".chars().count());
    }

    #[test]
    fn rejects_bad_prefix_length_and_key() {
        let key = derive_key("peanuts", ChromePlatform::MacOs);
        assert_eq!(
            decrypt_cookie_value(ChromePlatform::MacOs, &key, b"v20abcdef", ".example.com"),
            Err(CryptoError::UnsupportedPrefix)
        );
        assert_eq!(
            decrypt_cookie_value(ChromePlatform::MacOs, &key, b"v10", ".example.com"),
            Err(CryptoError::InvalidLength)
        );
        assert_eq!(
            decrypt_cookie_value(ChromePlatform::MacOs, &key, b"v10short", ".example.com"),
            Err(CryptoError::InvalidLength)
        );
        let mut encrypted = b"v10".to_vec();
        encrypted.extend_from_slice(&hex_to_bytes(TEST_CIPHER_HEX));
        assert_eq!(
            decrypt_cookie_value(
                ChromePlatform::MacOs,
                &derive_key("wrong", ChromePlatform::MacOs),
                &encrypted,
                ".example.com"
            ),
            Err(CryptoError::Decrypt)
        );
        // 篡改最后一字节导致 padding 错误。
        if let Some(last) = encrypted.last_mut() {
            *last ^= 0xff;
        }
        assert_eq!(
            decrypt_cookie_value(ChromePlatform::MacOs, &key, &encrypted, ".example.com"),
            Err(CryptoError::Decrypt)
        );
    }
}
