//! 地址文本解析：`host:port`、裸端口（默认 `127.0.0.1`）与 `[ipv6]:port`。

use std::fmt;

use thiserror::Error;

/// `host:port` 文本解析错误。
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AddrError {
    /// 输入为空。
    #[error("地址不能为空")]
    Empty,
    /// 缺少端口部分。
    #[error("缺少端口：`{0}`")]
    MissingPort(String),
    /// 端口不是合法的 `u16`。
    #[error("端口无效：`{0}`")]
    InvalidPort(String),
    /// 主机部分为空或含非法字符。
    #[error("主机部分无效：`{0}`")]
    InvalidHost(String),
}

/// 解析后的主机与端口（尚未做 DNS 解析）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPort {
    /// 主机名或 IP 字面量（IPv6 不带方括号）。
    pub host: String,
    /// 端口号。
    pub port: u16,
}

impl fmt::Display for HostPort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

impl HostPort {
    /// 解析 `host:port`、裸端口（默认主机 `127.0.0.1`）或 `[ipv6]:port`。
    ///
    /// # Errors
    ///
    /// 输入为空、缺少端口、端口越界或主机部分非法时返回对应的 [`AddrError`]。
    pub fn parse(input: &str) -> Result<Self, AddrError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(AddrError::Empty);
        }
        if let Some(rest) = trimmed.strip_prefix('[') {
            let Some((host, after)) = rest.split_once(']') else {
                return Err(AddrError::InvalidHost(trimmed.to_string()));
            };
            let host = host.trim();
            if host.is_empty() || !host.contains(':') {
                return Err(AddrError::InvalidHost(trimmed.to_string()));
            }
            let Some(port_str) = after.strip_prefix(':') else {
                return Err(AddrError::MissingPort(trimmed.to_string()));
            };
            let port = parse_port(port_str, trimmed)?;
            return Ok(Self { host: host.to_string(), port });
        }
        if trimmed.bytes().all(|b| b.is_ascii_digit()) {
            let port = parse_port(trimmed, trimmed)?;
            return Ok(Self { host: "127.0.0.1".to_string(), port });
        }
        let Some((host, port_str)) = trimmed.rsplit_once(':') else {
            return Err(AddrError::MissingPort(trimmed.to_string()));
        };
        let host = host.trim();
        if host.is_empty() || host.contains(':') || host.chars().any(char::is_whitespace) {
            return Err(AddrError::InvalidHost(trimmed.to_string()));
        }
        let port = parse_port(port_str, trimmed)?;
        Ok(Self { host: host.to_string(), port })
    }
}

fn parse_port(port_str: &str, full: &str) -> Result<u16, AddrError> {
    let s = port_str.trim();
    if s.is_empty() {
        return Err(AddrError::MissingPort(full.to_string()));
    }
    s.parse::<u16>().map_err(|_| AddrError::InvalidPort(full.to_string()))
}

/// 解析 `host:port`、`port`（缺省 `127.0.0.1`）或 `[ipv6]:port`。
///
/// # Errors
///
/// 同 [`HostPort::parse`]。
pub fn parse_host_port(input: &str) -> Result<HostPort, AddrError> {
    HostPort::parse(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_and_port() {
        let hp = parse_host_port("127.0.0.1:9999").unwrap();
        assert_eq!(hp.host, "127.0.0.1");
        assert_eq!(hp.port, 9999);
        assert_eq!(hp.to_string(), "127.0.0.1:9999");
    }

    #[test]
    fn parses_bare_port_with_default_host() {
        let hp = parse_host_port("9222").unwrap();
        assert_eq!(hp.host, "127.0.0.1");
        assert_eq!(hp.port, 9222);
    }

    #[test]
    fn parses_bracketed_ipv6() {
        let hp = parse_host_port("[::1]:9999").unwrap();
        assert_eq!(hp.host, "::1");
        assert_eq!(hp.port, 9999);
        assert_eq!(hp.to_string(), "[::1]:9999");
    }

    #[test]
    fn parses_hostname() {
        let hp = parse_host_port("example.com:80").unwrap();
        assert_eq!(hp.host, "example.com");
        assert_eq!(hp.port, 80);
    }

    #[test]
    fn rejects_invalid_inputs() {
        assert_eq!(parse_host_port(""), Err(AddrError::Empty));
        assert_eq!(parse_host_port("   "), Err(AddrError::Empty));
        assert!(matches!(parse_host_port("localhost"), Err(AddrError::MissingPort(_))));
        assert!(matches!(parse_host_port(":80"), Err(AddrError::InvalidHost(_))));
        assert!(matches!(parse_host_port("127.0.0.1:"), Err(AddrError::MissingPort(_))));
        assert!(matches!(parse_host_port("127.0.0.1:99999"), Err(AddrError::InvalidPort(_))));
        assert!(matches!(parse_host_port("[::1]"), Err(AddrError::MissingPort(_))));
        assert!(matches!(parse_host_port("::1:9999"), Err(AddrError::InvalidHost(_))));
        assert!(matches!(parse_host_port("[::1]:abc"), Err(AddrError::InvalidPort(_))));
    }
}
