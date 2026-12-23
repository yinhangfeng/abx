//! 统一节点网络客户端视图：普通 node 从 `[[node.hubs]]` 得到上游，hub 从自身配置得到
//! 一条 self-uplink。`abx connect`、`abw --cdp node://`、`abw nodes` 都只依赖这里解析出的
//! `(名称, 地址, token, source_node, 派生 node_key)`，不再各自处理 hub/node 特例。

use abx_core::config::{NodeConfig, NodeRole, is_valid_node_uid};
use abx_core::net::{HostPort, parse_host_port};

use crate::tunnel::enroll::{derive_hub_node_key, key_hash, validate_node_key};

/// 一个可用的节点网络客户端上传路由（对普通 node 是一个上游 hub；对 hub 是自身）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientUplink {
    /// 路由显示名（普通 node 为 hub 当前显示名快照；hub 为自身节点 id）。
    pub name: String,
    /// 路由稳定标识（普通 node 为 hub uid；hub 为自身 uid），用于无歧义选择与密钥派生。
    pub uid: String,
    /// 控制面地址（`host:port`）。
    pub address: String,
    /// 访问该控制面使用的共享网络 token。
    pub token: String,
    /// 发起访问时向目标/ hub 声明的稳定来源身份（本机 uid；hub 自身也是 uid）。
    pub source_node: String,
    /// 按该路由派生的客户端身份密钥（对应 `[node].node_key` 的派生值）。
    pub node_key: String,
}

fn trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

/// 校验本节点 uid 是否合法，并返回 uid / 显示名 / 根密钥。
fn node_identity(node: &NodeConfig) -> Result<(String, String, String), String> {
    let root_key = trimmed(node.node_key.as_deref()).ok_or_else(|| {
        "缺少 [node].node_key：请执行 `abx init --as hub` 或重启新版 `abx hub` 完成配置迁移"
            .to_string()
    })?;
    validate_node_key(root_key).map_err(|err| format!("[node].node_key 无效: {err}"))?;
    let uid =
        node.resolved_uid().ok_or_else(|| "配置缺少节点 uid：请执行 `abx init`".to_string())?;
    if !is_valid_node_uid(&uid) {
        return Err(format!("节点 uid `{uid}` 无效"));
    }
    let display = trimmed(node.id.as_deref()).unwrap_or(&uid).to_string();
    validate_node_key_id(&display)?;
    Ok((uid, display, root_key.to_string()))
}

/// hub 自身作为客户端使用的 uplink 显示名。
#[must_use]
pub fn hub_uplink_name(node: &NodeConfig) -> String {
    node_identity(node).map_or_else(|_| "hub".to_string(), |(_, display, _)| display)
}

/// hub 自身客户端身份密钥：按 hub 自身稳定 uid 派生（显示名改名不影响密钥）。
///
/// # Errors
///
/// `[node].node_key` 缺失、uid 非法或格式非法时返回错误文本。
pub fn hub_self_key(node: &NodeConfig) -> Result<String, String> {
    let (uid, _, root_key) = node_identity(node)?;
    Ok(derive_hub_node_key(&root_key, &uid))
}

/// hub 服务端期望的自身身份密钥摘要（用于校验 `source_node = "hub"` 的客户端）。
///
/// # Errors
///
/// 同 [`hub_self_key`]。
pub fn hub_self_key_hash(node: &NodeConfig) -> Result<String, String> {
    Ok(key_hash(&hub_self_key(node)?))
}

/// 将 hub 的监听地址映射为同一主机上的回环访问地址。
///
/// `0.0.0.0:port` → `127.0.0.1:port`，`[::]:port` → `[::1]:port`；已绑定具体非回环
/// 地址（如局域网 IP）时无法通过回环访问，明确报错而不是放宽 `source_node = "hub"`
/// 的回环限制。
///
/// # Errors
///
/// 监听地址非法、主机名无法保证回环，或绑定的是具体非回环 IP 时返回错误文本。
pub fn loopback_listen_address(listen: &str) -> Result<String, String> {
    let hp = parse_host_port(listen)
        .map_err(|err| format!("[node].listen 地址非法 `{listen}`: {err}"))?;
    let host = hp.host.trim();
    let loopback = if host == "0.0.0.0" {
        "127.0.0.1"
    } else if host == "::" {
        "::1"
    } else if host.eq_ignore_ascii_case("localhost") {
        "127.0.0.1"
    } else if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if ip.is_loopback() {
            host
        } else {
            return Err(format!(
                "hub 监听在具体非回环地址 `{host}`，无法从本机回环发起请求；请将 [node].listen 设为 0.0.0.0、:: 或回环地址"
            ));
        }
    } else {
        return Err(format!(
            "hub [node].listen 主机 `{host}` 无法保证回环访问；请使用 0.0.0.0、:: 或回环 IP"
        ));
    };
    Ok(HostPort { host: loopback.to_string(), port: hp.port }.to_string())
}

/// 根据本机角色解析客户端上传路由。
///
/// - `role = "hub"`：单条 self-uplink，地址由 `[node].listen` 推导为回环地址，
///   `source_node = "hub"`，身份密钥按自身 uplink 名派生；token 用 `[node].network_token`。
/// - 其他（普通 node）：逐个 `[[node.hubs]]` 生成 uplink，`source_node = [node].id`，
///   身份密钥按各 hub 名称独立派生。
///
/// 普通 node 的单个 hub token 为空时仍返回该 uplink（由调用方给出“待审批”等提示）；
/// hub 自身 token 为空则直接报错。
///
/// # Errors
///
/// 缺少 `[node].id` / `node_key`、hub 角色缺少 token、监听地址无法回环访问等返回错误文本。
pub fn resolve_uplinks(node: &NodeConfig) -> Result<Vec<ClientUplink>, String> {
    if node.role == Some(NodeRole::Hub) {
        let token = trimmed(Some(node.network_token.as_str()))
            .ok_or_else(|| "hub 尚未初始化网络 token，请执行 `abx init --as hub`".to_string())?
            .to_string();
        let address = loopback_listen_address(&node.listen)?;
        let (uid, display, root_key) = node_identity(node)?;
        let node_key = derive_hub_node_key(&root_key, &uid);
        return Ok(vec![ClientUplink {
            name: display,
            uid: uid.clone(),
            address,
            token,
            source_node: uid,
            node_key,
        }]);
    }
    if node.hubs.is_empty() {
        // 混合形态（无 role、无 hubs、有 token 且已有 node_key）无法区分“旧 hub”与
        // “尚未添加 hub 的普通 node”，客户端迁移不自动改写；给出明确诊断提示。
        if node.role.is_none() && !node.network_token.trim().is_empty() {
            return Err(
                "尚未配置 hub：普通 node 请执行 `abx node hub add <host[:port]>`；若本机是旧版 hub 配置，请重启一次 `abx hub` 或添加 `role = \"hub\"` 完成迁移"
                    .to_string(),
            );
        }
        return Err(
            "尚未配置 hub（先执行 `abx node hub add <host[:port]>` 并完成审批）".to_string()
        );
    }
    let (source_uid, _, root_key) = node_identity(node)?;
    Ok(node
        .hubs
        .iter()
        .map(|hub| {
            let uid = hub.canonical_id().to_string();
            let node_key = derive_hub_node_key(&root_key, hub.key_salt());
            ClientUplink {
                name: hub.display_name().to_string(),
                uid,
                address: hub.address.clone(),
                token: hub.network_token.trim().to_string(),
                source_node: source_uid.clone(),
                node_key,
            }
        })
        .collect())
}

fn validate_node_key_id(id: &str) -> Result<(), String> {
    crate::tunnel::enroll::validate_node_id(id).map_err(|err| format!("[node].id 无效: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use abx_core::config::{NodeHub, node_uid_from_key};

    const ROOT_KEY: &str = "root-key-0123456789abcdef0123456789abcdef";

    fn hub_node(key: Option<&str>) -> NodeConfig {
        NodeConfig {
            role: Some(NodeRole::Hub),
            id: Some("hub-a".to_string()),
            uid: Some(node_uid_from_key(ROOT_KEY)),
            listen: "0.0.0.0:7940".to_string(),
            network_token: "hub-token".to_string(),
            node_key: key.map(str::to_string),
            ..NodeConfig::default()
        }
    }

    #[test]
    fn hub_self_uplink_uses_uid_identity_and_name_is_display_only() {
        let node = hub_node(Some(ROOT_KEY));
        let uid = node_uid_from_key(ROOT_KEY);
        let uplinks = resolve_uplinks(&node).unwrap();
        assert_eq!(uplinks.len(), 1);
        let uplink = &uplinks[0];
        assert_eq!(uplink.name, "hub-a");
        assert_eq!(uplink.uid, uid);
        assert_eq!(uplink.address, "127.0.0.1:7940");
        assert_eq!(uplink.token, "hub-token");
        assert_eq!(uplink.source_node, uid);
        assert_eq!(uplink.node_key, derive_hub_node_key(ROOT_KEY, &uid));
        assert_eq!(hub_self_key_hash(&node).unwrap(), key_hash(&uplink.node_key));

        let mut renamed = node.clone();
        renamed.id = Some("hub-b".to_string());
        assert_eq!(hub_uplink_name(&renamed), "hub-b");
        assert_eq!(hub_self_key(&renamed).unwrap(), hub_self_key(&node).unwrap());
    }

    #[test]
    fn normal_node_uplinks_derive_per_hub_uid_and_preserve_legacy_salt() {
        let node = NodeConfig {
            role: Some(NodeRole::Node),
            id: Some("mac".to_string()),
            uid: Some(node_uid_from_key(ROOT_KEY)),
            node_key: Some(ROOT_KEY.to_string()),
            hubs: vec![
                NodeHub {
                    uid: "u-hub-a".to_string(),
                    name: "hub-a".to_string(),
                    key_salt: String::new(),
                    address: "203.0.113.10:7940".to_string(),
                    network_token: "token-a".to_string(),
                },
                NodeHub {
                    uid: "u-win11".to_string(),
                    name: "win11".to_string(),
                    key_salt: "old-local-name".to_string(),
                    address: "127.0.0.1:7940".to_string(),
                    network_token: String::new(),
                },
            ],
            ..NodeConfig::default()
        };
        let uplinks = resolve_uplinks(&node).unwrap();
        assert_eq!(uplinks.len(), 2);
        assert_eq!(uplinks[0].name, "hub-a");
        assert_eq!(uplinks[0].uid, "u-hub-a");
        assert_eq!(uplinks[0].source_node, node_uid_from_key(ROOT_KEY));
        assert_eq!(uplinks[0].node_key, derive_hub_node_key(ROOT_KEY, "u-hub-a"));
        assert_eq!(uplinks[1].token, "");
        assert_eq!(uplinks[1].node_key, derive_hub_node_key(ROOT_KEY, "old-local-name"));
    }

    #[test]
    fn loopback_mapping_handles_wildcards_and_rejects_concrete_non_loopback() {
        assert_eq!(loopback_listen_address("0.0.0.0:7940").unwrap(), "127.0.0.1:7940");
        assert_eq!(loopback_listen_address("[::]:7940").unwrap(), "[::1]:7940");
        assert_eq!(loopback_listen_address("127.0.0.1:7940").unwrap(), "127.0.0.1:7940");
        assert_eq!(loopback_listen_address("[::1]:7940").unwrap(), "[::1]:7940");
        assert_eq!(loopback_listen_address("localhost:7940").unwrap(), "127.0.0.1:7940");
        let err = loopback_listen_address("203.0.113.10:7940").unwrap_err();
        assert!(err.contains("非回环"), "{err}");
        assert!(loopback_listen_address("myhost.lan:7940").is_err());
    }

    #[test]
    fn resolver_requires_identity_for_both_roles() {
        let mut hub = hub_node(None);
        let err = resolve_uplinks(&hub).unwrap_err();
        assert!(err.contains("node_key"), "{err}");
        hub.node_key = Some(ROOT_KEY.to_string());
        hub.network_token.clear();
        let err = resolve_uplinks(&hub).unwrap_err();
        assert!(err.contains("token"), "{err}");

        let node = NodeConfig {
            role: Some(NodeRole::Node),
            id: Some("mac".to_string()),
            hubs: vec![NodeHub {
                uid: "u-hub-a".to_string(),
                name: "hub-a".to_string(),
                key_salt: String::new(),
                address: "127.0.0.1:7940".to_string(),
                network_token: "t".to_string(),
            }],
            ..NodeConfig::default()
        };
        let err = resolve_uplinks(&node).unwrap_err();
        assert!(err.contains("node_key"), "{err}");
    }

    #[test]
    fn mixed_hub_shape_reports_migration_hint() {
        let node = NodeConfig {
            role: None,
            id: Some("hub-a".to_string()),
            node_key: Some(ROOT_KEY.to_string()),
            network_token: "hub-token".to_string(),
            listen: "127.0.0.1:7940".to_string(),
            ..NodeConfig::default()
        };
        let err = resolve_uplinks(&node).unwrap_err();
        assert!(err.contains("旧版 hub 配置"), "{err}");
        assert!(err.contains("普通 node"), "{err}");
    }
}
