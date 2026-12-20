//! 节点网络控制协议消息模型（纯数据，无 IO）。

use serde::{Deserialize, Serialize};

/// 节点之间 / 节点与 hub 之间的一条 JSON 行消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeMessage {
    /// 普通节点向 hub 注册并保持控制连接。
    Register {
        /// 共享令牌。
        token: String,
        /// 节点 id。
        node_id: String,
        /// 节点监听的 TCP 端口。
        listen_port: u16,
        /// 节点声明的直连地址（可选；缺省由 hub 使用来源 IP + `listen_port`）。
        advertise: Option<String>,
    },
    /// 注册成功。
    RegisterOk {
        /// 节点 id。
        node_id: String,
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
        /// 目标节点 id。
        node_id: String,
        /// 是否在线。
        online: bool,
        /// 可用直连地址（可能为空，届时走 hub 中继）。
        direct_addr: Option<String>,
    },
    /// 直连节点：握手并转发到本地 `target_port`。
    Connect {
        /// 共享令牌。
        token: String,
        /// 目标端口。
        target_port: u16,
    },
    /// 直连握手成功，之后是裸字节流。
    ConnectOk,
    /// 请求通过 hub 中继到另一个节点。
    RelayOpen {
        /// 共享令牌。
        token: String,
        /// 目标节点 id。
        target_node: String,
        /// 目标端口。
        target_port: u16,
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
        /// 目标端口。
        target_port: u16,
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
        /// 失败原因。
        message: String,
    },
    /// 控制连接心跳请求。
    Ping,
    /// 控制连接心跳响应。
    Pong,
    /// 错误响应。
    Error {
        /// 错误信息。
        message: String,
    },
}

impl NodeMessage {
    /// 构造一条错误消息。
    #[must_use]
    pub fn error(message: impl Into<String>) -> Self {
        Self::Error { message: message.into() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_tagged_json() {
        let msg = NodeMessage::RelayOpen {
            token: "t".to_string(),
            target_node: "mac-1".to_string(),
            target_port: 9222,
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

        let failed =
            NodeMessage::RelayFailed { stream_id: "s1".to_string(), message: "denied".to_string() };
        let json = serde_json::to_string(&failed).unwrap();
        assert!(json.contains("\"type\":\"relay_failed\""), "{json}");
        assert_eq!(serde_json::from_str::<NodeMessage>(&json).unwrap(), failed);

        for (msg, tag) in [(NodeMessage::Ping, "ping"), (NodeMessage::Pong, "pong")] {
            let json = serde_json::to_string(&msg).unwrap();
            assert!(json.contains(&format!("\"type\":\"{tag}\"")), "{json}");
            assert_eq!(serde_json::from_str::<NodeMessage>(&json).unwrap(), msg);
        }
    }
}
