//! 节点网络控制协议消息模型（纯数据，无 IO）。

use serde::{Deserialize, Serialize};

/// 当前节点控制协议版本。
pub const NODE_PROTOCOL_VERSION: u8 = 3;

/// 节点能力：支持通过控制面请求 cookie source 立即补推快照。
pub const NODE_CAP_COOKIE_REFRESH: &str = "cookie_refresh_v1";

/// Chrome 访问一次性授权 grant 的有效期（秒）。
pub const GRANT_TTL_SECS: u64 = 30;

fn default_protocol_version() -> u8 {
    NODE_PROTOCOL_VERSION
}

/// 节点协议信封：给每条控制消息附带协议版本与可选的请求关联 id。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeEnvelope {
    /// 协议版本；缺省按当前版本解析，便于兼容未携带 version 的旧消息。
    #[serde(default = "default_protocol_version")]
    pub version: u8,
    /// 请求关联 id；请求方生成，响应方原样回显，推送/心跳可为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub req_id: Option<String>,
    /// 具体控制消息；`type` 字段与消息字段平铺在同一 JSON 对象中。
    #[serde(flatten)]
    pub message: NodeMessage,
}

impl NodeEnvelope {
    /// 用当前协议版本包装一条消息（不带 `req_id`）。
    #[must_use]
    pub fn new(message: NodeMessage) -> Self {
        Self { version: NODE_PROTOCOL_VERSION, req_id: None, message }
    }

    /// 附加请求关联 id。
    #[must_use]
    pub fn with_req_id(mut self, req_id: impl Into<String>) -> Self {
        self.req_id = Some(req_id.into());
        self
    }
}

/// 节点协议错误的结构化错误码（用于客户端按语义处理，而非匹配文案）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// 共享 token 无效或已轮换。
    InvalidToken,
    /// 节点身份密钥缺失或与 hub 登记不匹配。
    InvalidIdentity,
    /// 目标节点策略拒绝访问。
    Forbidden,
}

/// 一个节点可供 `abw nodes` 展示的 Chrome 状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChromeNodeInfo {
    /// 目标节点 id（`hub` 表示 hub 自身）。
    pub node_id: String,
    /// 目标节点不可变稳定 uid（旧 hub 缺省为空字符串）。
    #[serde(default)]
    pub node_uid: String,
    /// 节点自述说明（帮助 agent 选择 cookie source；旧节点缺省为空）。
    #[serde(default)]
    pub description: String,
    /// 节点当前是否在线。
    pub online: bool,
    /// 当前发起节点是否被允许访问其 Chrome。
    pub allowed: bool,
    /// 目标节点的 Chrome 调试端口。
    pub chrome_port: u16,
    /// 目标节点本机 Chrome 调试端口是否正在监听（未允许/离线时为 false）。
    pub chrome_listening: bool,
    /// Chrome 144+ 的浏览器级 WebSocket 路径（来自 `DevToolsActivePort`）；旧版 Chrome 或旧节点缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chrome_ws_path: Option<String>,
    /// 拒绝或离线原因。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// 节点之间 / 节点与 hub 之间的一条 JSON 行消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeMessage {
    /// 发现握手：`abx node hub add` 在写入配置前读取 hub 的显示名与稳定 uid。
    HubInfo,
    /// hub 身份信息响应。
    HubInfoOk {
        /// hub 当前显示名。
        node_id: String,
        /// hub 不可变稳定 uid。
        node_uid: String,
        /// hub 支持的控制面能力（旧 hub 缺省为空）。
        #[serde(default)]
        capabilities: Vec<String>,
    },
    /// 新节点向 hub 申请加入（携带本地自动生成的节点密钥，无需预配置共享 token）。
    Enroll {
        /// 节点不可变稳定 uid。
        #[serde(default)]
        node_uid: String,
        /// 节点当前显示名 id。
        node_id: String,
        /// 节点自述说明（可为空；旧节点缺省为空）。
        #[serde(default)]
        description: String,
        /// 节点本地自动生成的密钥（仅节点与 hub 之间传输）。
        node_key: String,
        /// 节点监听的 TCP 端口。
        listen_port: u16,
        /// 节点声明的直连地址（可选）。
        advertise: Option<String>,
    },
    /// 加入申请已记录，等待 hub 管理员在 hub 本机执行 `abx hub approve <node-id>`。
    EnrollPending {
        /// 节点 id。
        node_id: String,
    },
    /// hub 管理员已批准，下发网络共享 token。
    EnrollOk {
        /// 节点当前显示名 id。
        node_id: String,
        /// 下发的节点网络共享 token。
        token: String,
        /// hub 当前显示名（供节点刷新本地快照）。
        #[serde(default)]
        hub_id: String,
        /// hub 不可变稳定 uid（供节点刷新本地配置）。
        #[serde(default)]
        hub_uid: String,
    },
    /// 加入申请被拒绝（被吊销、id 被其他密钥占用或节点 id 非法等）。
    EnrollRejected {
        /// 拒绝原因。
        message: String,
    },
    /// 普通节点向 hub 注册并保持控制连接。
    Register {
        /// 共享令牌。
        token: String,
        /// 节点不可变稳定 uid。
        #[serde(default)]
        node_uid: String,
        /// 节点当前显示名 id。
        node_id: String,
        /// 节点自述说明（可为空；旧节点缺省为空）。
        #[serde(default)]
        description: String,
        /// 按 hub 派生的节点身份密钥（hub 校验登记摘要，防止冒充目标节点控制连接）。
        #[serde(default)]
        node_key: String,
        /// 节点监听的 TCP 端口。
        listen_port: u16,
        /// 节点声明的直连地址（可选；缺省由 hub 使用来源 IP + `listen_port`）。
        advertise: Option<String>,
        /// 节点支持的控制面能力（旧节点缺省为空）。
        #[serde(default)]
        capabilities: Vec<String>,
    },
    /// 注册成功。
    RegisterOk {
        /// 节点当前显示名 id。
        node_id: String,
        /// hub 当前显示名（供节点刷新本地快照）。
        #[serde(default)]
        hub_id: String,
        /// hub 不可变稳定 uid（供节点刷新本地配置）。
        #[serde(default)]
        hub_uid: String,
    },
    /// 查询某个节点的直连地址。
    Lookup {
        /// 共享令牌。
        token: String,
        /// 目标节点 id。
        node_id: String,
    },
    /// 查询结果。
    LookupOk {
        /// 目标节点当前显示名。
        node_id: String,
        /// 目标节点不可变稳定 uid。
        #[serde(default)]
        node_uid: String,
        /// 是否在线。
        online: bool,
        /// 可用直连地址（可能为空，届时走 hub 中继）。
        direct_addr: Option<String>,
    },
    /// 直连节点：握手并转发到本地 `target_port`。
    Connect {
        /// 共享令牌。
        token: String,
        /// 发起节点 id（allowlist 目标用于校验 grant 的来源绑定）。
        #[serde(default)]
        source_node: String,
        /// 按 hub 派生的发起节点身份密钥（目标据此校验 grant 绑定）。
        #[serde(default)]
        node_key: String,
        /// 目标端口。
        target_port: u16,
        /// `chrome_access = "allowlist"` 时由 hub 协调目标节点签发的一次性 grant。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grant: Option<String>,
    },
    /// 直连握手成功，之后是裸字节流。
    ConnectOk,
    /// 请求通过 hub 中继到另一个节点。
    RelayOpen {
        /// 共享令牌。
        token: String,
        /// 发起节点 id（allowlist 目标用于校验 grant 的来源绑定）。
        #[serde(default)]
        source_node: String,
        /// 按 hub 派生的发起节点身份密钥（目标据此校验 grant 绑定）。
        #[serde(default)]
        node_key: String,
        /// 目标节点 id。
        target_node: String,
        /// 目标端口。
        target_port: u16,
        /// 经由 hub 中继时同样携带并校验一次性 grant。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grant: Option<String>,
    },
    /// hub 已与目标节点建立中继，之后是裸字节流。
    RelayOpenOk {
        /// hub 分配的中继流 id。
        stream_id: String,
    },
    /// hub 通过控制连接通知目标节点加入中继流。
    RelayRequest {
        /// 中继流 id。
        stream_id: String,
        /// 发起节点 id（allowlist 目标用于校验 grant 的来源绑定）。
        #[serde(default)]
        source_node: String,
        /// 按 hub 派生的发起节点身份密钥（目标据此校验 grant 绑定）。
        #[serde(default)]
        node_key: String,
        /// 目标端口。
        target_port: u16,
        /// 发起方携带的一次性 grant（由 hub 透传给目标节点校验）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grant: Option<String>,
    },
    /// 目标节点连接 hub 并申请加入中继流。
    RelayJoin {
        /// 共享令牌。
        token: String,
        /// 中继流 id。
        stream_id: String,
        /// 申请加入的节点 id（必须与 hub 记录的 `target_node` 一致）。
        node_id: String,
    },
    /// 中继加入成功。
    RelayJoinOk {
        /// 中继流 id。
        stream_id: String,
    },
    /// 目标节点无法完成中继请求（如目标端口不在白名单、本地端口不可达）；经控制连接回传 hub 以便快速失败。
    RelayFailed {
        /// 中继流 id。
        stream_id: String,
        /// 是否因缺少 Chrome 访问 grant（客户端应申请 grant 后重试）；旧对端缺省 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grant_required: Option<bool>,
        /// 失败原因。
        message: String,
    },
    /// 发起节点请 hub 协调目标节点签发 Chrome/远程端口访问 grant。
    Authorize {
        /// 共享令牌。
        token: String,
        /// 发起节点 id（hub 本机可用 `"hub"`）。
        source_node: String,
        /// 按 hub 派生的发起节点身份密钥（hub 校验登记摘要）。
        #[serde(default)]
        node_key: String,
        /// 目标节点 id；`"hub"` 表示 hub 自身。
        target_node: String,
        /// 目标端口。
        target_port: u16,
    },
    /// 目标节点允许访问，返回一次性 grant。
    AuthorizeOk {
        /// 一次性随机 grant。
        grant: String,
        /// 有效期（秒）。
        expires_in_secs: u64,
    },
    /// hub 向目标节点控制连接转发访问判定请求。
    AccessRequest {
        /// hub 生成的请求 id。
        request_id: String,
        /// 发起节点 id。
        source_node: String,
        /// 发起节点密钥摘要（hub 校验身份后附带，供目标节点绑定 grant 来源）。
        #[serde(default)]
        source_key_hash: String,
        /// 目标端口。
        target_port: u16,
    },
    /// 目标节点返回的访问判定与（允许时）一次性 grant。
    AccessDecision {
        /// 对应 [`NodeMessage::AccessRequest`] 的请求 id。
        request_id: String,
        /// 是否允许。
        allowed: bool,
        /// 允许时签发的一次性 grant。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grant: Option<String>,
        /// grant 有效期（秒）。
        #[serde(default)]
        expires_in_secs: u64,
        /// 拒绝原因。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// 发起节点向 hub 查询当前可访问的节点 Chrome 列表。
    ListChrome {
        /// 共享令牌。
        token: String,
        /// 发起节点 id。
        source_node: String,
        /// 按 hub 派生的发起节点身份密钥。
        #[serde(default)]
        node_key: String,
    },
    /// 可访问节点 Chrome 状态列表。
    ListChromeOk {
        /// 各节点状态。
        nodes: Vec<ChromeNodeInfo>,
    },
    /// hub 向目标节点转发 Chrome 可用性探测。
    AccessProbe {
        /// hub 生成的请求 id。
        request_id: String,
        /// 发起节点 id。
        source_node: String,
    },
    /// 目标节点返回 Chrome 可用性探测结果。
    AccessProbeResult {
        /// 对应 [`NodeMessage::AccessProbe`] 的请求 id。
        request_id: String,
        /// 当前发起节点是否被允许。
        allowed: bool,
        /// 目标 Chrome 端口。
        chrome_port: u16,
        /// 本机 Chrome 端口是否正在监听。
        chrome_listening: bool,
        /// Chrome 144+ 的浏览器级 WebSocket 路径（来自 `DevToolsActivePort`）；旧版 Chrome/旧节点缺省。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chrome_ws_path: Option<String>,
        /// 拒绝原因。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// 发起节点向 hub 请求让某个 cookie source 立即补推快照。
    CookieRefresh {
        /// 共享令牌。
        token: String,
        /// 发起节点（requester）的稳定 uid。
        source_node: String,
        /// 按 hub 派生的发起节点身份密钥。
        #[serde(default)]
        node_key: String,
        /// cookie source 节点选择器（uid 或显示名）。
        target_node: String,
        /// 发送时间（Unix 秒），用于限制控制帧重放窗口。
        #[serde(default)]
        sent_at: i64,
        /// 一次性随机 nonce（hex），hub 在时效窗口内去重。
        #[serde(default)]
        nonce: String,
    },
    /// hub 向 source 节点转发补拉请求。
    CookieRefreshRequest {
        /// hub 生成的请求 id。
        request_id: String,
        /// 发起节点稳定 uid。
        requester_uid: String,
        /// 发起节点显示名（旧 peer 配置兼容）。
        #[serde(default)]
        requester_node_id: String,
        /// 转发该请求的 hub 稳定 uid。
        hub_uid: String,
    },
    /// source 节点完成补推。
    CookieRefreshOk {
        /// 对应 [`NodeMessage::CookieRefreshRequest`] 的请求 id。
        request_id: String,
        /// 快照 cookie 条数。
        cookies: usize,
        /// 快照生成时间（Unix 秒）。
        generated_at: i64,
    },
    /// source 节点补推失败。
    CookieRefreshFailed {
        /// 对应 [`NodeMessage::CookieRefreshRequest`] 的请求 id。
        request_id: String,
        /// 失败原因。
        message: String,
    },
    /// 控制连接心跳请求。
    Ping,
    /// 控制连接心跳响应。
    Pong,
    /// 错误响应。
    Error {
        /// 可选的机器可读错误码。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<ErrorCode>,
        /// 该拒绝是否因缺少 Chrome 访问 grant（客户端应申请 grant 后重试）；旧对端缺省 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grant_required: Option<bool>,
        /// 错误信息。
        message: String,
    },
}

impl NodeMessage {
    /// 构造一条无结构化错误码的错误消息。
    #[must_use]
    pub fn error(message: impl Into<String>) -> Self {
        Self::Error { code: None, grant_required: None, message: message.into() }
    }

    /// 构造一条带结构化错误码的错误消息。
    #[must_use]
    pub fn error_with_code(code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Error { code: Some(code), grant_required: None, message: message.into() }
    }

    /// 构造一条明确标记“需要 Chrome 访问 grant”的拒绝错误。
    #[must_use]
    pub fn error_grant_required(message: impl Into<String>) -> Self {
        Self::Error {
            code: Some(ErrorCode::Forbidden),
            grant_required: Some(true),
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_tagged_json() {
        let msg = NodeMessage::RelayOpen {
            token: "t".to_string(),
            source_node: "source".to_string(),
            node_key: "key".to_string(),
            target_node: "mac-1".to_string(),
            target_port: 9222,
            grant: Some("g".to_string()),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"relay_open\""), "{json}");
        let back: NodeMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back, msg);

        let join = NodeMessage::RelayJoin {
            token: "t".to_string(),
            stream_id: "s1".to_string(),
            node_id: "mac-1".to_string(),
        };
        let json = serde_json::to_string(&join).unwrap();
        assert!(json.contains("\"type\":\"relay_join\""), "{json}");
        assert!(json.contains("\"node_id\":\"mac-1\""), "{json}");
        assert_eq!(serde_json::from_str::<NodeMessage>(&json).unwrap(), join);

        let failed = NodeMessage::RelayFailed {
            stream_id: "s1".to_string(),
            grant_required: None,
            message: "denied".to_string(),
        };
        let json = serde_json::to_string(&failed).unwrap();
        assert!(json.contains("\"type\":\"relay_failed\""), "{json}");
        assert_eq!(serde_json::from_str::<NodeMessage>(&json).unwrap(), failed);

        for (msg, tag) in [(NodeMessage::Ping, "ping"), (NodeMessage::Pong, "pong")] {
            let json = serde_json::to_string(&msg).unwrap();
            assert!(json.contains(&format!("\"type\":\"{tag}\"")), "{json}");
            assert_eq!(serde_json::from_str::<NodeMessage>(&json).unwrap(), msg);
        }
    }

    #[test]
    fn cookie_refresh_messages_roundtrip_and_tolerate_old_capabilities() {
        let refresh = NodeMessage::CookieRefresh {
            token: "t".to_string(),
            source_node: "u-sink".to_string(),
            node_key: "key".to_string(),
            target_node: "u-source".to_string(),
            sent_at: 1_700_000_000,
            nonce: "0123456789abcdef0123456789abcdef".to_string(),
        };
        let json = serde_json::to_string(&refresh).unwrap();
        assert!(json.contains("\"type\":\"cookie_refresh\""), "{json}");
        assert_eq!(serde_json::from_str::<NodeMessage>(&json).unwrap(), refresh);

        let request = NodeMessage::CookieRefreshRequest {
            request_id: "r1".to_string(),
            requester_uid: "u-sink".to_string(),
            requester_node_id: "sink".to_string(),
            hub_uid: "u-hub".to_string(),
        };
        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("\"type\":\"cookie_refresh_request\""), "{json}");
        assert_eq!(serde_json::from_str::<NodeMessage>(&json).unwrap(), request);

        let ok = NodeMessage::CookieRefreshOk {
            request_id: "r1".to_string(),
            cookies: 12,
            generated_at: 1_700_000_000,
        };
        let json = serde_json::to_string(&ok).unwrap();
        assert!(json.contains("\"type\":\"cookie_refresh_ok\""), "{json}");
        assert_eq!(serde_json::from_str::<NodeMessage>(&json).unwrap(), ok);

        let failed = NodeMessage::CookieRefreshFailed {
            request_id: "r1".to_string(),
            message: "denied".to_string(),
        };
        let json = serde_json::to_string(&failed).unwrap();
        assert!(json.contains("\"type\":\"cookie_refresh_failed\""), "{json}");
        assert_eq!(serde_json::from_str::<NodeMessage>(&json).unwrap(), failed);

        // 旧 hub 的 HubInfoOk / 旧节点 Register 不带 capabilities，按空列表解析。
        let info: NodeMessage =
            serde_json::from_str(r#"{"type":"hub_info_ok","node_id":"hub","node_uid":"u-hub"}"#)
                .unwrap();
        assert!(
            matches!(info, NodeMessage::HubInfoOk { capabilities, .. } if capabilities.is_empty())
        );
        let register: NodeMessage = serde_json::from_str(
            r#"{"type":"register","token":"t","node_id":"mac-1","listen_port":7940,"advertise":null}"#,
        )
        .unwrap();
        assert!(
            matches!(register, NodeMessage::Register { capabilities, .. } if capabilities.is_empty())
        );
    }

    #[test]
    fn chrome_node_info_tolerates_old_peers_without_new_fields() {
        let info: ChromeNodeInfo = serde_json::from_str(
            r#"{
                "nodeId": "mac-1",
                "online": true,
                "allowed": true,
                "chromePort": 9222,
                "chromeListening": true
            }"#,
        )
        .unwrap();
        assert_eq!(info.node_id, "mac-1");
        assert_eq!(info.node_uid, "");
        assert!(info.chrome_ws_path.is_none());

        let probe: NodeMessage = serde_json::from_str(
            r#"{
                "type": "access_probe_result",
                "request_id": "r1",
                "allowed": true,
                "chrome_port": 9222,
                "chrome_listening": true
            }"#,
        )
        .unwrap();
        assert!(matches!(
            probe,
            NodeMessage::AccessProbeResult { allowed: true, chrome_ws_path: None, .. }
        ));
    }

    #[test]
    fn envelope_carries_version_and_req_id_flat_on_wire() {
        let envelope = NodeEnvelope::new(NodeMessage::Lookup {
            token: "t".to_string(),
            node_id: "mac-1".to_string(),
        })
        .with_req_id("req-1");
        let json = serde_json::to_string(&envelope).unwrap();
        assert!(json.contains(&format!("\"version\":{NODE_PROTOCOL_VERSION}")), "{json}");
        assert!(json.contains("\"req_id\":\"req-1\""), "{json}");
        assert!(json.contains("\"type\":\"lookup\""), "{json}");
        assert_eq!(serde_json::from_str::<NodeEnvelope>(&json).unwrap(), envelope);

        // 旧消息缺少 version/req_id 时按当前版本解析。
        let legacy: NodeEnvelope = serde_json::from_str(r#"{"type":"ping"}"#).unwrap();
        assert_eq!(legacy.version, NODE_PROTOCOL_VERSION);
        assert_eq!(legacy.req_id, None);
        assert_eq!(legacy.message, NodeMessage::Ping);
    }
}
