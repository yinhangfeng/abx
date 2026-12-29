//! macOS Chrome v10 Cookie 解密：PBKDF2-HMAC-SHA1 派生密钥、AES-128-CBC 解密与
//! Chrome 127+ host-bound 前缀剥离。

use aes::Aes128;
use cbc::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use pbkdf2::pbkdf2_hmac;
use sha1::Sha1;
use sha2::{Digest, Sha256};

#[cfg(test)]
use cbc::cipher::BlockEncryptMut;

const SALT: &[u8] = b"saltysalt";
const ITERATIONS: u32 = 1003;
const KEY_LEN: usize = 16;
const IV: [u8; 16] = [0x20; 16];
const V10_PREFIX: &[u8] = b"v10";
const HOST_BOUND_PREFIX_LEN: usize = 32;

/// Chrome Cookie 解密错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    /// 密文不是受支持的 `v10` 格式。
    #[error("不支持的 Chrome Cookie 加密前缀（仅支持 v10）")]
    UnsupportedPrefix,
    /// 密文长度非法（空或不是 AES 块大小整数倍）。
    #[error("Chrome Cookie 密文长度非法")]
    InvalidLength,
    /// AES-CBC 解密或 PKCS#7 去填充失败。
    #[error("Chrome Cookie 密文解密失败")]
    Decrypt,
}

/// 根据 Chrome Safe Storage 密码派生 AES-128 密钥。
#[must_use]
pub fn derive_key(password: &str) -> [u8; KEY_LEN] {
    let mut key = [0u8; KEY_LEN];
    pbkdf2_hmac::<Sha1>(password.as_bytes(), SALT, ITERATIONS, &mut key);
    key
}

/// 解密一条 Chrome macOS `v10` Cookie 值，并剥离可选的 host-bound 前缀。
///
/// # Errors
///
/// 密文前缀/长度非法、AES-CBC 解密失败或 PKCS#7 填充无效时返回错误。
pub fn decrypt_cookie_value(
    key: &[u8; KEY_LEN],
    encrypted: &[u8],
    host_key: &str,
) -> Result<String, CryptoError> {
    let body = encrypted.strip_prefix(V10_PREFIX).ok_or(CryptoError::UnsupportedPrefix)?;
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

/// Chrome 127+ 在 macOS 上会在明文前附加 32 字节 `SHA-256(host_key)`；仅精确匹配时剥离。
fn strip_host_bound_prefix<'a>(plain: &'a [u8], host_key: &str) -> &'a [u8] {
    if plain.len() >= HOST_BOUND_PREFIX_LEN {
        let digest = Sha256::digest(host_key.as_bytes());
        if plain[..HOST_BOUND_PREFIX_LEN] == digest[..] {
            return &plain[HOST_BOUND_PREFIX_LEN..];
        }
    }
    plain
}

/// 测试用加密：生成 `v10` 密文；`host_key` 为 `Some` 时附加 host-bound 前缀。
#[cfg(test)]
pub(crate) fn encrypt_v10(key: &[u8; KEY_LEN], value: &[u8], host_key: Option<&str>) -> Vec<u8> {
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
    let mut out = V10_PREFIX.to_vec();
    out.extend_from_slice(ciphertext);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY_HEX: &str = "d9a09d499b4e1b7461f28e67972c6dbd";
    const TEST_CIPHER_HEX: &str = "6dca7d6b5cbca13a61d36f60543066a6";

    fn hex_to_bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|idx| u8::from_str_radix(&hex[idx..idx + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn derive_key_matches_pbkdf2_sha1_vector() {
        let key = derive_key("peanuts");
        assert_eq!(key.to_vec(), hex_to_bytes(TEST_KEY_HEX));
        assert_ne!(derive_key("other"), key);
    }

    #[test]
    fn decrypts_fixed_v10_vector() {
        let key = derive_key("peanuts");
        let mut encrypted = b"v10".to_vec();
        encrypted.extend_from_slice(&hex_to_bytes(TEST_CIPHER_HEX));
        let value = decrypt_cookie_value(&key, &encrypted, ".example.com").unwrap();
        assert_eq!(value, "hello-cookie");
    }

    #[test]
    fn roundtrips_with_and_without_host_bound_prefix() {
        let key = derive_key("test-password");
        let plain = encrypt_v10(&key, b"cookie-value", None);
        assert_eq!(decrypt_cookie_value(&key, &plain, ".example.com").unwrap(), "cookie-value");

        let bound = encrypt_v10(&key, b"bound-value", Some(".example.com"));
        assert_eq!(decrypt_cookie_value(&key, &bound, ".example.com").unwrap(), "bound-value");
        // host 不匹配时前缀不剥离，原样返回（不破坏旧数据）。
        let mismatched = decrypt_cookie_value(&key, &bound, ".other.com").unwrap();
        assert_ne!(mismatched, "bound-value");
        assert!(mismatched.ends_with("bound-value"));
        assert!(mismatched.chars().count() > "bound-value".chars().count());
    }

    #[test]
    fn rejects_bad_prefix_length_and_key() {
        let key = derive_key("peanuts");
        assert_eq!(
            decrypt_cookie_value(&key, b"v20abcdef", ".example.com"),
            Err(CryptoError::UnsupportedPrefix)
        );
        assert_eq!(
            decrypt_cookie_value(&key, b"v10", ".example.com"),
            Err(CryptoError::InvalidLength)
        );
        assert_eq!(
            decrypt_cookie_value(&key, b"v10short", ".example.com"),
            Err(CryptoError::InvalidLength)
        );
        let mut encrypted = b"v10".to_vec();
        encrypted.extend_from_slice(&hex_to_bytes(TEST_CIPHER_HEX));
        assert_eq!(
            decrypt_cookie_value(&derive_key("wrong"), &encrypted, ".example.com"),
            Err(CryptoError::Decrypt)
        );
        // 篡改最后一字节导致 padding 错误。
        if let Some(last) = encrypted.last_mut() {
            *last ^= 0xff;
        }
        assert_eq!(
            decrypt_cookie_value(&key, &encrypted, ".example.com"),
            Err(CryptoError::Decrypt)
        );
    }
}
