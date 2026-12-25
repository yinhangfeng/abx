use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use abx_core::{NodeEnvelope, NodeMessage};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener as TokioListener;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

use super::client::lookup_direct;
use super::enroll;
use super::hub::serve_hub_with_registry;
use super::node::{serve_node, serve_node_with_identity};
use super::*;

static REGISTRY_COUNTER: AtomicUsize = AtomicUsize::new(0);
const TEST_NODE_KEY: &str = "test-node-key-0123456789abcdef0123456789";
const TEST_HUB_ROOT_KEY: &str = "test-hub-root-key-0123456789abcdef0123456789";

fn test_hub_key_hash(hub_id: &str) -> String {
    enroll::key_hash(&enroll::derive_hub_node_key(TEST_HUB_ROOT_KEY, hub_id))
}

fn approved_registry(ids: &[&str], path: Option<PathBuf>) -> PathBuf {
    let path = path.unwrap_or_else(|| {
        std::env::temp_dir().join(format!(
            "abx-tunnel-registry-{}-{}.json",
            std::process::id(),
            REGISTRY_COUNTER.fetch_add(1, Ordering::Relaxed)
        ))
    });
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let registry = enroll::Registry {
        version: 1,
        nodes: ids
            .iter()
            .map(|id| enroll::NodeRecord {
                node_uid: String::new(),
                node_id: (*id).to_string(),
                description: String::new(),
                key_hash: enroll::key_hash(TEST_NODE_KEY),
                status: enroll::EnrollmentStatus::Approved,
                listen_port: 7940,
                advertise: None,
                last_addr: None,
                created_at: now,
                updated_at: now,
            })
            .collect(),
    };
    std::fs::write(&path, serde_json::to_string(&registry).unwrap()).unwrap();
    path
}

fn approved_leaf_registry() -> PathBuf {
    approved_registry(&["leaf", "fake", "source"], None)
}

async fn echo_server() -> (SocketAddr, JoinHandle<()>) {
    let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0_u8; 1024];
                while let Ok(n) = socket.read(&mut buf).await {
                    if n == 0 || socket.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    (addr, handle)
}

async fn start_hub(id: &str, token: &str, allowed_ports: Vec<u16>) -> (SocketAddr, JoinHandle<()>) {
    let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = spawn_hub_on(listener, id, token, allowed_ports);
    (addr, handle)
}

fn spawn_hub_on(
    listener: TokioListener,
    id: &str,
    token: &str,
    allowed_ports: Vec<u16>,
) -> JoinHandle<()> {
    let hub_id = id.to_string();
    let token = token.to_string();
    let self_direct = listener.local_addr().ok().map(|addr| addr.to_string());
    let nodes_path = approved_leaf_registry();
    let hub_key_hash = test_hub_key_hash(&hub_id);
    tokio::spawn(async move {
        let _ = serve_hub_with_registry(
            listener,
            hub_id,
            token,
            hub_key_hash,
            self_direct,
            allowed_ports,
            nodes_path,
            None,
            std::future::pending::<()>(),
        )
        .await;
    })
}

fn spawn_hub_on_with_shutdown(
    listener: TokioListener,
    id: &str,
    token: &str,
    allowed_ports: Vec<u16>,
    notify: Arc<tokio::sync::Notify>,
) -> JoinHandle<()> {
    let hub_id = id.to_string();
    let token = token.to_string();
    let self_direct = listener.local_addr().ok().map(|addr| addr.to_string());
    let nodes_path = approved_leaf_registry();
    let hub_key_hash = test_hub_key_hash(&hub_id);
    tokio::spawn(async move {
        let _ = serve_hub_with_registry(
            listener,
            hub_id,
            token,
            hub_key_hash,
            self_direct,
            allowed_ports,
            nodes_path,
            None,
            async move {
                notify.notified().await;
            },
        )
        .await;
    })
}

async fn start_leaf(
    id: &str,
    token: &str,
    hub: SocketAddr,
    advertise: Option<String>,
    allowed_ports: Vec<u16>,
) -> (SocketAddr, JoinHandle<()>) {
    let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let advertise = advertise.or_else(|| Some(addr.to_string()));
    let id = id.to_string();
    let token = token.to_string();
    let handle = tokio::spawn(async move {
        let _ = serve_node(
            listener,
            id,
            token,
            advertise,
            hub,
            allowed_ports,
            std::future::pending::<()>(),
        )
        .await;
    });
    (addr, handle)
}

async fn wait_online_within(hub_addr: SocketAddr, token: &str, node_id: &str, timeout: Duration) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if lookup_direct(hub_addr, token, node_id).await.is_ok() {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "等待节点 {node_id} 上线超时");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_online(hub_addr: SocketAddr, token: &str, node_id: &str) {
    wait_online_within(hub_addr, token, node_id, Duration::from_secs(3)).await;
}

async fn raw_exchange(addr: SocketAddr, msg: &NodeMessage) -> NodeMessage {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    write_message(&mut stream, msg).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), read_envelope(&mut stream))
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .message
}

async fn echo_roundtrip(mut stream: TcpStream, payload: &[u8]) {
    stream.write_all(payload).await.unwrap();
    let mut buf = vec![0_u8; payload.len()];
    tokio::time::timeout(Duration::from_secs(2), stream.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(buf, payload);
}

#[test]
fn token_matches_is_length_and_value_checked() {
    assert!(token_matches("secret", "secret"));
    assert!(!token_matches("secret", "secre"));
    assert!(!token_matches("secret", "secret2"));
    assert!(!token_matches("secret", "wrong"));
    assert!(!token_matches("", ""));
    assert!(!token_matches("secret", ""));
}

#[test]
fn random_stream_ids_are_unique_and_hex() {
    let a = random_stream_id().unwrap();
    let b = random_stream_id().unwrap();
    assert_eq!(a.len(), 32);
    assert!(a.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_ne!(a, b);
    let req = new_req_id().unwrap();
    assert_eq!(req.len(), 16);
    assert!(req.bytes().all(|b| b.is_ascii_hexdigit()));
}

#[test]
fn validate_advertise_accepts_host_port_and_rejects_garbage() {
    for good in ["10.0.0.2:7940", "host.example:7940", "[::1]:7940"] {
        assert!(validate_advertise(good).is_ok(), "{good}");
    }
    for bad in ["", "10.0.0.2", "host:0", "http://evil.example:7940", "evil/path:7940", "a b:7940"]
    {
        assert!(validate_advertise(bad).is_err(), "{bad}");
    }
}

#[test]
fn auth_limiter_blocks_after_threshold_and_success_resets() {
    let limiter = AuthLimiter {
        entries: Mutex::new(HashMap::new()),
        max_failures: 3,
        window: Duration::from_secs(60),
        block: Duration::from_secs(30),
    };
    let ip: IpAddr = "127.0.0.1".parse().unwrap();
    assert!(!limiter.is_blocked(ip));
    limiter.record_failure(ip);
    limiter.record_failure(ip);
    assert!(!limiter.is_blocked(ip));
    limiter.record_success(ip);
    limiter.record_failure(ip);
    limiter.record_failure(ip);
    assert!(!limiter.is_blocked(ip), "成功鉴权后计数应清零");
    limiter.record_failure(ip);
    assert!(limiter.is_blocked(ip));
}

#[tokio::test]
async fn read_message_rejects_oversized_bad_utf8_and_bad_json() {
    let (mut writer, mut reader) = tokio::io::duplex(MAX_CONTROL_LINE + 1024);
    let oversized = vec![b'a'; MAX_CONTROL_LINE + 1];
    writer.write_all(&oversized).await.unwrap();
    writer.write_all(b"\n").await.unwrap();
    assert!(read_message(&mut reader).await.unwrap_err().to_string().contains("过长"));

    let (mut writer, mut reader) = tokio::io::duplex(1024);
    writer.write_all(&[0xff, 0xfe, b'\n']).await.unwrap();
    assert!(read_message(&mut reader).await.unwrap_err().to_string().contains("UTF-8"));

    let (mut writer, mut reader) = tokio::io::duplex(1024);
    writer.write_all(b"{\"type\":\"connect\",\"token\":\"top-secret\" broken\n").await.unwrap();
    let err = read_message(&mut reader).await.unwrap_err().to_string();
    assert!(err.contains("解析节点协议消息失败"), "{err}");
    assert!(!err.contains("top-secret"), "错误信息不应回显原始行: {err}");

    let (mut writer, mut reader) = tokio::io::duplex(1024);
    writer.write_all(b"\n").await.unwrap();
    assert!(read_message(&mut reader).await.unwrap().is_none());
}

#[tokio::test]
async fn cookie_refresh_routes_to_online_source_and_returns_generated_at() {
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![9222]).await;

    // 伪装成一个已注册且声明 cookie_refresh_v1 的 source 节点。
    let mut source_conn = TcpStream::connect(hub_addr).await.unwrap();
    write_message(
        &mut source_conn,
        &NodeMessage::Register {
            token: "secret".to_string(),
            node_uid: String::new(),
            node_id: "source".to_string(),
            description: String::new(),
            node_key: TEST_NODE_KEY.to_string(),
            listen_port: 7940,
            advertise: None,
            capabilities: vec![abx_core::NODE_CAP_COOKIE_REFRESH.to_string()],
        },
    )
    .await
    .unwrap();
    let registered = read_envelope(&mut source_conn).await.unwrap().unwrap();
    assert!(matches!(registered.message, NodeMessage::RegisterOk { .. }));

    let source_task = tokio::spawn(async move {
        loop {
            let Some(envelope) = read_envelope(&mut source_conn).await.unwrap() else { break };
            if let NodeMessage::CookieRefreshRequest { request_id, .. } = envelope.message {
                write_reply(
                    &mut source_conn,
                    envelope.req_id.as_deref(),
                    &NodeMessage::CookieRefreshOk {
                        request_id,
                        cookies: 7,
                        generated_at: 1_700_000_001,
                    },
                )
                .await
                .unwrap();
                break;
            }
        }
    });

    let (cookies, generated_at) =
        request_cookie_refresh(hub_addr, "secret", "leaf", TEST_NODE_KEY, "source").await.unwrap();
    assert_eq!(cookies, 7);
    assert_eq!(generated_at, 1_700_000_001);
    source_task.await.unwrap();
    hub_task.abort();
}

#[tokio::test]
async fn cookie_refresh_reports_missing_worker_and_offline_target() {
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![9222]).await;

    let resp = raw_exchange(
        hub_addr,
        &NodeMessage::CookieRefresh {
            token: "secret".to_string(),
            source_node: "leaf".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
            target_node: "hub".to_string(),
            sent_at: i64::try_from(
                SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            )
            .unwrap_or(i64::MAX),
            nonce: random_stream_id().unwrap(),
        },
    )
    .await;
    assert!(
        matches!(&resp, NodeMessage::Error { message, .. } if message.contains("未运行 cookie source worker")),
        "{resp:?}"
    );

    let resp = raw_exchange(
        hub_addr,
        &NodeMessage::CookieRefresh {
            token: "secret".to_string(),
            source_node: "leaf".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
            target_node: "offline-node".to_string(),
            sent_at: i64::try_from(
                SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            )
            .unwrap_or(i64::MAX),
            nonce: random_stream_id().unwrap(),
        },
    )
    .await;
    assert!(
        matches!(&resp, NodeMessage::Error { message, .. } if message.contains("不在线")),
        "{resp:?}"
    );

    hub_task.abort();
}

#[tokio::test]
async fn cookie_refresh_rejects_replayed_nonce() {
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![9222]).await;
    let frame = NodeMessage::CookieRefresh {
        token: "secret".to_string(),
        source_node: "leaf".to_string(),
        node_key: TEST_NODE_KEY.to_string(),
        target_node: "offline-node".to_string(),
        sent_at: i64::try_from(
            SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        )
        .unwrap_or(i64::MAX),
        nonce: random_stream_id().unwrap(),
    };
    let first = raw_exchange(hub_addr, &frame).await;
    assert!(matches!(&first, NodeMessage::Error { message, .. } if message.contains("不在线")));
    let second = raw_exchange(hub_addr, &frame).await;
    assert!(
        matches!(&second, NodeMessage::Error { message, .. } if message.contains("nonce 已使用")),
        "{second:?}"
    );
    hub_task.abort();
}

#[tokio::test]
async fn unknown_first_message_gets_error_and_garbage_is_closed() {
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![9222]).await;
    let resp = raw_exchange(hub_addr, &NodeMessage::ConnectOk).await;
    assert!(
        matches!(resp, NodeMessage::Error { message, .. } if message.contains("不支持的首条消息"))
    );

    let mut stream = TcpStream::connect(hub_addr).await.unwrap();
    stream.write_all(b"not-json\n").await.unwrap();
    let mut buf = [0_u8; 16];
    let n =
        tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await.unwrap().unwrap();
    assert_eq!(n, 0, "畸形首消息应直接断开");
    hub_task.abort();
}

#[tokio::test]
async fn rejects_wrong_token_on_all_hub_and_node_paths() {
    let (echo_addr, echo_task) = echo_server().await;
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![echo_addr.port()]).await;
    let (leaf_addr, leaf_task) =
        start_leaf("leaf", "secret", hub_addr, None, vec![echo_addr.port()]).await;
    wait_online(hub_addr, "secret", "leaf").await;

    let hub_msgs = [
        NodeMessage::Register {
            node_uid: String::new(),
            token: "wrong".to_string(),
            node_id: "evil".to_string(),
            description: String::new(),
            listen_port: 1234,
            advertise: None,
            node_key: TEST_NODE_KEY.to_string(),
            capabilities: Vec::new(),
        },
        NodeMessage::Lookup { token: "wrong".to_string(), node_id: "leaf".to_string() },
        NodeMessage::RelayOpen {
            token: "wrong".to_string(),
            source_node: String::new(),
            node_key: String::new(),
            target_node: "leaf".to_string(),
            target_port: echo_addr.port(),
            grant: None,
        },
        NodeMessage::RelayJoin {
            token: "wrong".to_string(),
            stream_id: "x".to_string(),
            node_id: "leaf".to_string(),
        },
        NodeMessage::Connect {
            token: "wrong".to_string(),
            source_node: String::new(),
            node_key: String::new(),
            target_port: echo_addr.port(),
            grant: None,
        },
    ];
    for msg in &hub_msgs {
        let resp = raw_exchange(hub_addr, msg).await;
        assert!(
            matches!(&resp, NodeMessage::Error { code: Some(ErrorCode::InvalidToken), message, .. } if message.contains("token 无效")),
            "期望 token 无效，得到 {resp:?}"
        );
    }
    let resp = raw_exchange(
        leaf_addr,
        &NodeMessage::Connect {
            token: "wrong".to_string(),
            source_node: String::new(),
            node_key: String::new(),
            target_port: echo_addr.port(),
            grant: None,
        },
    )
    .await;
    assert!(matches!(
        &resp,
        NodeMessage::Error { code: Some(ErrorCode::InvalidToken), message, .. }
            if message.contains("token 无效")
    ));

    // 错误 token 不应影响后续正确 token 的连接。
    let resp = raw_exchange(
        hub_addr,
        &NodeMessage::Lookup { token: "secret".to_string(), node_id: "leaf".to_string() },
    )
    .await;
    assert!(matches!(resp, NodeMessage::LookupOk { online: true, .. }));
    hub_task.abort();
    leaf_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn repeated_auth_failures_block_source_ip() {
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![9222]).await;
    for _ in 0..AUTH_MAX_FAILURES {
        let resp = raw_exchange(
            hub_addr,
            &NodeMessage::Lookup { token: "wrong".to_string(), node_id: "hub".to_string() },
        )
        .await;
        assert!(matches!(resp, NodeMessage::Error { .. }));
    }
    // 封禁期内即使 token 正确也会被 accept 直接丢弃（无响应）。
    let mut stream = TcpStream::connect(hub_addr).await.unwrap();
    write_message(
        &mut stream,
        &NodeMessage::Lookup { token: "secret".to_string(), node_id: "hub".to_string() },
    )
    .await
    .unwrap();
    let resp =
        tokio::time::timeout(Duration::from_secs(2), read_message(&mut stream)).await.unwrap();
    assert!(matches!(resp, Ok(None)) || resp.is_err(), "封禁期内应直接断开，得到 {resp:?}");
    hub_task.abort();
}

#[tokio::test]
async fn rejects_invalid_advertise_on_register() {
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![9222]).await;
    for bad in ["http://evil.example:7940", "evil.example:0", "evil.example"] {
        let resp = raw_exchange(
            hub_addr,
            &NodeMessage::Register {
                node_uid: String::new(),
                token: "secret".to_string(),
                node_id: "leaf".to_string(),
                description: String::new(),
                listen_port: 7940,
                advertise: Some(bad.to_string()),
                node_key: TEST_NODE_KEY.to_string(),
                capabilities: Vec::new(),
            },
        )
        .await;
        assert!(
            matches!(&resp, NodeMessage::Error { message, .. } if message.contains("advertise")),
            "advertise={bad} 应被拒绝，得到 {resp:?}"
        );
    }
    hub_task.abort();
}

#[tokio::test]
async fn connects_directly_when_advertised_addr_is_reachable() {
    let (echo_addr, echo_task) = echo_server().await;
    let allowed = vec![echo_addr.port()];
    let (hub_addr, hub_task) = start_hub("hub", "secret", allowed.clone()).await;
    let (_leaf_addr, leaf_task) = start_leaf("leaf", "secret", hub_addr, None, allowed).await;
    wait_online(hub_addr, "secret", "leaf").await;

    let stream = open_tunnel(hub_addr, "secret", "leaf", echo_addr.port()).await.unwrap();
    echo_roundtrip(stream, b"hello-direct").await;

    leaf_task.abort();
    hub_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn falls_back_to_hub_relay_when_direct_unreachable() {
    let (echo_addr, echo_task) = echo_server().await;
    let allowed = vec![echo_addr.port()];
    let (hub_addr, hub_task) = start_hub("hub", "secret", allowed.clone()).await;
    let (_leaf_addr, leaf_task) =
        start_leaf("leaf", "secret", hub_addr, Some("127.0.0.1:1".to_string()), allowed).await;
    wait_online(hub_addr, "secret", "leaf").await;

    let stream = open_tunnel(hub_addr, "secret", "leaf", echo_addr.port()).await.unwrap();
    echo_roundtrip(stream, b"hello-relay").await;

    leaf_task.abort();
    hub_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn rejects_ports_outside_whitelist_on_direct_and_relay() {
    let (echo_addr, echo_task) = echo_server().await;
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![]).await;
    let (_leaf_addr, leaf_task) = start_leaf("leaf", "secret", hub_addr, None, vec![]).await;
    wait_online(hub_addr, "secret", "leaf").await;

    // 直连 Connect 被 node 白名单拒绝。
    let resp = raw_exchange(
        hub_addr,
        &NodeMessage::Lookup { token: "secret".to_string(), node_id: "leaf".to_string() },
    )
    .await;
    let direct_addr = match resp {
        NodeMessage::LookupOk { direct_addr: Some(addr), .. } => addr,
        other => panic!("意外响应 {other:?}"),
    };
    let leaf_addr: SocketAddr = direct_addr.parse().unwrap();
    let resp = raw_exchange(
        leaf_addr,
        &NodeMessage::Connect {
            token: "secret".to_string(),
            source_node: String::new(),
            node_key: String::new(),
            target_port: echo_addr.port(),
            grant: None,
        },
    )
    .await;
    assert!(
        matches!(&resp, NodeMessage::Error { message, .. } if message.contains("不在允许转发列表"))
    );

    // hub 作为目标的 RelayOpen 被 hub 白名单拒绝。
    let resp = raw_exchange(
        hub_addr,
        &NodeMessage::RelayOpen {
            token: "secret".to_string(),
            source_node: String::new(),
            node_key: String::new(),
            target_node: "hub".to_string(),
            target_port: echo_addr.port(),
            grant: None,
        },
    )
    .await;
    assert!(
        matches!(&resp, NodeMessage::Error { message, .. } if message.contains("不在允许转发列表"))
    );

    // 端到端：直连失败后走中继，中继也被目标节点白名单拒绝并快速失败（不等待 15s）。
    let started = Instant::now();
    let err = open_tunnel(hub_addr, "secret", "leaf", echo_addr.port()).await.unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("中继失败") && text.contains("不在允许转发列表"), "{text}");
    assert!(started.elapsed() < Duration::from_secs(3), "应快速失败，耗时 {:?}", started.elapsed());

    leaf_task.abort();
    hub_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn unreachable_local_port_relays_fail_fast() {
    let (echo_addr, echo_task) = echo_server().await;
    let closed_listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    let allowed = vec![closed_port];
    let (hub_addr, hub_task) = start_hub("hub", "secret", allowed.clone()).await;
    let (_leaf_addr, leaf_task) = start_leaf("leaf", "secret", hub_addr, None, allowed).await;
    wait_online(hub_addr, "secret", "leaf").await;
    // 在 hub/leaf 绑定端口后再释放，避免它们的临时端口恰好复用到 `closed_port`。
    drop(closed_listener);

    let started = Instant::now();
    let err = open_tunnel(hub_addr, "secret", "leaf", closed_port).await.unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("中继失败") && text.contains("连接本地端口"), "{text}");
    assert!(started.elapsed() < Duration::from_secs(3), "应快速失败，耗时 {:?}", started.elapsed());

    leaf_task.abort();
    hub_task.abort();
    echo_task.abort();
    let _ = echo_addr;
}

#[tokio::test]
async fn offline_node_lookup_returns_error() {
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![9222]).await;
    let err = open_tunnel(hub_addr, "secret", "ghost", 9222).await.unwrap_err();
    assert!(format!("{err:#}").contains("未找到节点 `ghost`"));
    hub_task.abort();
}

#[tokio::test]
async fn rejects_wrong_token_basic_lookup() {
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![9222]).await;
    let err = lookup_direct(hub_addr, "wrong", "hub").await.unwrap_err();
    assert!(format!("{err:#}").contains("token 无效"), "{err:#}");
    hub_task.abort();
}

#[tokio::test]
async fn relay_join_must_match_target_node_identity() {
    let (echo_addr, echo_task) = echo_server().await;
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![echo_addr.port()]).await;

    // 伪装成名为 fake 的节点注册一条控制连接（advertise 指向不可达端口，迫使走中继）。
    let mut control = TcpStream::connect(hub_addr).await.unwrap();
    write_message(
        &mut control,
        &NodeMessage::Register {
            node_uid: String::new(),
            token: "secret".to_string(),
            node_id: "fake".to_string(),
            description: String::new(),
            listen_port: 1,
            advertise: Some("127.0.0.1:1".to_string()),
            node_key: TEST_NODE_KEY.to_string(),
            capabilities: Vec::new(),
        },
    )
    .await
    .unwrap();
    let ok = read_message(&mut control).await.unwrap().unwrap();
    assert!(matches!(ok, NodeMessage::RegisterOk { .. }));

    let opener =
        tokio::spawn(
            async move { open_tunnel(hub_addr, "secret", "fake", echo_addr.port()).await },
        );
    // 读取 hub 下发的 RelayRequest 以拿到 stream_id。
    let request = tokio::time::timeout(Duration::from_secs(2), read_message(&mut control))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let NodeMessage::RelayRequest { stream_id, .. } = request else {
        panic!("期望 RelayRequest，得到 {request:?}");
    };

    // 其他节点冒名加入 → 拒绝，且不消耗该 pending 流。
    let resp = raw_exchange(
        hub_addr,
        &NodeMessage::RelayJoin {
            token: "secret".to_string(),
            stream_id: stream_id.clone(),
            node_id: "impostor".to_string(),
        },
    )
    .await;
    assert!(
        matches!(&resp, NodeMessage::Error { message, .. } if message.contains("不属于该节点"))
    );

    // 真正的目标节点加入 → 配对成功。
    let mut joined = TcpStream::connect(hub_addr).await.unwrap();
    write_message(
        &mut joined,
        &NodeMessage::RelayJoin {
            token: "secret".to_string(),
            stream_id,
            node_id: "fake".to_string(),
        },
    )
    .await
    .unwrap();
    let join_ok = read_message(&mut joined).await.unwrap().unwrap();
    assert!(matches!(join_ok, NodeMessage::RelayJoinOk { .. }));

    let mut opener_stream = opener.await.unwrap().unwrap();
    opener_stream.write_all(b"ping").await.unwrap();
    let mut buf = [0_u8; 4];
    tokio::time::timeout(Duration::from_secs(2), joined.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"ping");
    joined.write_all(b"pong").await.unwrap();
    let mut buf = [0_u8; 4];
    tokio::time::timeout(Duration::from_secs(2), opener_stream.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"pong");

    hub_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn node_responds_to_control_ping_with_pong() {
    let fake_hub = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let fake_hub_addr = fake_hub.local_addr().unwrap();
    let (_leaf_addr, leaf_task) =
        start_leaf("leaf", "secret", fake_hub_addr, None, vec![9222]).await;

    let (mut control, _) = fake_hub.accept().await.unwrap();
    let register = read_envelope(&mut control).await.unwrap().unwrap();
    assert!(matches!(register.message, NodeMessage::Register { .. }));
    assert!(register.req_id.is_some(), "Register 请求应携带 req_id");
    write_reply(
        &mut control,
        register.req_id.as_deref(),
        &NodeMessage::RegisterOk {
            node_id: "leaf".to_string(),
            hub_id: "hub".to_string(),
            hub_uid: "hub".to_string(),
        },
    )
    .await
    .unwrap();
    write_message(&mut control, &NodeMessage::Ping).await.unwrap();
    let pong = tokio::time::timeout(Duration::from_secs(2), read_message(&mut control))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(pong, Some(NodeMessage::Pong)), "得到 {pong:?}");
    leaf_task.abort();
}

#[tokio::test]
async fn local_forwarder_once_copies_bytes() {
    let (echo_addr, echo_task) = echo_server().await;
    let allowed = vec![echo_addr.port()];
    let (hub_addr, hub_task) = start_hub("hub", "secret", allowed).await;
    let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = serve_local_forwarder(
            listener,
            hub_addr,
            "secret".to_string(),
            "hub".to_string(),
            echo_addr.port(),
            true,
        )
        .await;
    });
    let client = TcpStream::connect(addr).await.unwrap();
    echo_roundtrip(client, b"ping").await;
    let _ = handle.await;
    hub_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn local_forwarder_handles_concurrent_connections_and_half_close() {
    let (echo_addr, echo_task) = echo_server().await;
    let allowed = vec![echo_addr.port()];
    let (hub_addr, hub_task) = start_hub("hub", "secret", allowed.clone()).await;
    let (_leaf_addr, leaf_task) = start_leaf("leaf", "secret", hub_addr, None, allowed).await;
    wait_online(hub_addr, "secret", "leaf").await;

    let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let forwarder = tokio::spawn(async move {
        let _ = serve_local_forwarder(
            listener,
            hub_addr,
            "secret".to_string(),
            "leaf".to_string(),
            echo_addr.port(),
            false,
        )
        .await;
    });

    let first = tokio::spawn(async move {
        let stream = TcpStream::connect(addr).await.unwrap();
        echo_roundtrip(stream, &vec![b'a'; 8 * 1024]).await;
    });
    let second = tokio::spawn(async move {
        let stream = TcpStream::connect(addr).await.unwrap();
        echo_roundtrip(stream, &vec![b'b'; 8 * 1024]).await;
    });
    first.await.unwrap();
    second.await.unwrap();

    // 半关闭：客户端 shutdown 写端后仍能读回响应，随后读到 EOF。
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(b"half-close").await.unwrap();
    stream.shutdown().await.unwrap();
    let mut received = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, b"half-close");

    forwarder.abort();
    leaf_task.abort();
    hub_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn forwarder_thread_roundtrips_through_node() {
    let (echo_addr, echo_task) = echo_server().await;
    let allowed = vec![echo_addr.port()];
    let (hub_addr, hub_task) = start_hub("hub", "secret", allowed.clone()).await;
    let (_leaf_addr, leaf_task) = start_leaf("leaf", "secret", hub_addr, None, allowed).await;
    wait_online(hub_addr, "secret", "leaf").await;

    let local_port = spawn_forwarder_thread(
        hub_addr.to_string(),
        "secret".to_string(),
        "leaf".to_string(),
        echo_addr.port(),
    )
    .unwrap();
    let stream = TcpStream::connect(("127.0.0.1", local_port)).await.unwrap();
    echo_roundtrip(stream, b"via-forwarder-thread").await;

    leaf_task.abort();
    hub_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn node_reconnects_after_hub_restart() {
    let (echo_addr, echo_task) = echo_server().await;
    let allowed = vec![echo_addr.port()];
    let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let hub_addr = listener.local_addr().unwrap();
    let notify = Arc::new(tokio::sync::Notify::new());
    let hub_task =
        spawn_hub_on_with_shutdown(listener, "hub", "secret", allowed.clone(), notify.clone());
    let (_leaf_addr, leaf_task) =
        start_leaf("leaf", "secret", hub_addr, None, allowed.clone()).await;
    wait_online(hub_addr, "secret", "leaf").await;

    // 模拟 hub 重启：优雅关闭旧 hub（断开已注册节点），在原地址重新拉起。
    notify.notify_one();
    tokio::time::timeout(Duration::from_secs(2), hub_task).await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let restarted = TokioListener::bind(hub_addr).await.unwrap();
    let hub_task2 = spawn_hub_on(restarted, "hub", "secret", allowed);
    wait_online_within(hub_addr, "secret", "leaf", Duration::from_secs(6)).await;

    let stream = open_tunnel(hub_addr, "secret", "leaf", echo_addr.port()).await.unwrap();
    echo_roundtrip(stream, b"after-restart").await;

    leaf_task.abort();
    hub_task2.abort();
    echo_task.abort();
}

#[tokio::test]
async fn enroll_requires_approval_and_revoked_node_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let nodes_path = dir.path().join("hub-nodes.json");
    let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let hub_addr = listener.local_addr().unwrap();
    let token = "secret".to_string();
    let nodes_clone = nodes_path.clone();
    let task = tokio::spawn(async move {
        let _ = serve_hub_with_registry(
            listener,
            "hub".to_string(),
            token,
            test_hub_key_hash("hub"),
            Some(hub_addr.to_string()),
            vec![9222],
            nodes_clone,
            None,
            std::future::pending::<()>(),
        )
        .await;
    });
    let key = "c".repeat(64);
    let enroll = NodeMessage::Enroll {
        node_uid: String::new(),
        node_id: "new-node".into(),
        description: String::new(),
        node_key: key.clone(),
        listen_port: 7940,
        advertise: Some("127.0.0.1:7940".into()),
    };
    let first = raw_exchange(hub_addr, &enroll).await;
    assert!(matches!(first, NodeMessage::EnrollPending { .. }), "{first:?}");

    let pending_register = raw_exchange(
        hub_addr,
        &NodeMessage::Register {
            node_uid: String::new(),
            token: "secret".into(),
            node_id: "new-node".into(),
            description: String::new(),
            listen_port: 7940,
            advertise: None,
            node_key: key.clone(),
            capabilities: Vec::new(),
        },
    )
    .await;
    assert!(
        matches!(&pending_register, NodeMessage::Error { message, .. } if message.contains("尚未获得")),
        "未审批节点应被拒绝注册: {pending_register:?}"
    );

    enroll::approve_node(&nodes_path, "new-node").unwrap();
    let approved = raw_exchange(hub_addr, &enroll).await;
    match approved {
        NodeMessage::EnrollOk { node_id, token, .. } => {
            assert_eq!(node_id, "new-node");
            assert_eq!(token, "secret");
        }
        other => panic!("批准后应下发 token，实际: {other:?}"),
    }
    let registered = raw_exchange(
        hub_addr,
        &NodeMessage::Register {
            node_uid: String::new(),
            token: "secret".into(),
            node_id: "new-node".into(),
            description: String::new(),
            listen_port: 7940,
            advertise: None,
            node_key: key.clone(),
            capabilities: Vec::new(),
        },
    )
    .await;
    assert!(matches!(registered, NodeMessage::RegisterOk { .. }), "{registered:?}");

    enroll::revoke_node(&nodes_path, "new-node").unwrap();
    let rejected = raw_exchange(hub_addr, &enroll).await;
    assert!(matches!(rejected, NodeMessage::EnrollRejected { .. }), "{rejected:?}");
    let denied_register = raw_exchange(
        hub_addr,
        &NodeMessage::Register {
            node_uid: String::new(),
            token: "secret".into(),
            node_id: "new-node".into(),
            description: String::new(),
            listen_port: 7940,
            advertise: None,
            node_key: key.clone(),
            capabilities: Vec::new(),
        },
    )
    .await;
    assert!(
        matches!(&denied_register, NodeMessage::Error { message, .. } if message.contains("吊销")),
        "吊销节点应被拒绝注册: {denied_register:?}"
    );
    task.abort();
}

#[tokio::test]
async fn register_rejects_unapproved_node_even_with_valid_shared_token() {
    let (hub_addr, hub_task) = start_hub("hub", "secret", vec![9222]).await;
    let resp = raw_exchange(
        hub_addr,
        &NodeMessage::Register {
            node_uid: String::new(),
            token: "secret".to_string(),
            node_id: "new-node".to_string(),
            description: String::new(),
            listen_port: 7940,
            advertise: None,
            node_key: TEST_NODE_KEY.to_string(),
            capabilities: Vec::new(),
        },
    )
    .await;
    assert!(
        matches!(&resp, NodeMessage::Error { message, .. } if message.contains("未在 hub 登记")),
        "未登记节点应被拒绝: {resp:?}"
    );
    hub_task.abort();
}

#[tokio::test]
async fn node_without_token_enrolls_persists_token_and_comes_online_after_approval() {
    let dir = tempfile::tempdir().unwrap();
    let nodes_path = dir.path().join("hub-nodes.json");
    let config_path = dir.path().join("config.toml");
    let key = "d".repeat(64);
    let hub_listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let hub_addr = hub_listener.local_addr().unwrap();
    std::fs::write(
        &config_path,
        format!("[node]\nlisten = \"127.0.0.1:7940\"\nnode_key = \"{key}\"\n\n[[node.hubs]]\nname = \"hub\"\naddress = \"{hub_addr}\"\nnetwork_token = \"\"\n"),
    )
    .unwrap();
    let hub_task = tokio::spawn(async move {
        let _ = serve_hub_with_registry(
            hub_listener,
            "hub".to_string(),
            "secret".to_string(),
            test_hub_key_hash("hub"),
            Some(hub_addr.to_string()),
            vec![],
            nodes_path,
            None,
            std::future::pending::<()>(),
        )
        .await;
    });
    let node_listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let node_addr = node_listener.local_addr().unwrap();
    let config_path_for_node = config_path.clone();
    let node_task = tokio::spawn(async move {
        let _ = serve_node_with_identity(
            node_listener,
            "leaf-auto".to_string(),
            String::new(),
            Some(key),
            Some(node_addr.to_string()),
            hub_addr,
            vec![],
            Some(config_path_for_node),
            None,
            std::future::pending::<()>(),
        )
        .await;
    });

    // 等待节点自动发起 Enroll，然后在 hub 审批注册表上批准。
    let registry_path = dir.path().join("hub-nodes.json");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let registry = enroll::load(&registry_path).unwrap_or_default();
        if registry.nodes.iter().any(|r| r.node_id == "leaf-auto") {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "等待节点自动申请超时");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    enroll::approve_node(&registry_path, "leaf-auto").unwrap();
    wait_online_within(hub_addr, "secret", "leaf-auto", Duration::from_secs(6)).await;

    // 节点拿到 token 后应写回配置并保留 node_key。
    let config = Config::parse(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(config.node.hubs[0].network_token, "secret");
    assert_eq!(config.node.node_key.as_deref().map(str::len), Some(64));
    node_task.abort();
    hub_task.abort();
}

#[tokio::test]
async fn token_rotation_disconnects_node_and_it_re_enrolls_with_node_key() {
    let dir = tempfile::tempdir().unwrap();
    let nodes_path = dir.path().join("hub-nodes.json");
    let hub_config = dir.path().join("hub.toml");
    let node_config = dir.path().join("node.toml");
    let key = "e".repeat(64);
    std::fs::write(&hub_config, "[node]\nnetwork_token = \"old-token\"\n").unwrap();
    let hub_listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let hub_addr = hub_listener.local_addr().unwrap();
    std::fs::write(
        &node_config,
        format!("[node]\nlisten = \"127.0.0.1:7940\"\nnode_key = \"{key}\"\n\n[[node.hubs]]\nname = \"hub\"\naddress = \"{hub_addr}\"\nnetwork_token = \"\"\n"),
    )
    .unwrap();
    let hub_task = {
        let nodes_path = nodes_path.clone();
        let hub_config = hub_config.clone();
        tokio::spawn(async move {
            let _ = serve_hub_with_registry(
                hub_listener,
                "hub".to_string(),
                "old-token".to_string(),
                test_hub_key_hash("hub"),
                Some(hub_addr.to_string()),
                vec![],
                nodes_path,
                Some(hub_config),
                std::future::pending::<()>(),
            )
            .await;
        })
    };
    let node_listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let node_addr = node_listener.local_addr().unwrap();
    let node_task = {
        let node_config = node_config.clone();
        tokio::spawn(async move {
            let _ = serve_node_with_identity(
                node_listener,
                "leaf-rot".to_string(),
                String::new(),
                Some(key),
                Some(node_addr.to_string()),
                hub_addr,
                vec![],
                Some(node_config),
                None,
                std::future::pending::<()>(),
            )
            .await;
        })
    };

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let registry = enroll::load(&nodes_path).unwrap_or_default();
        if registry.nodes.iter().any(|r| r.node_id == "leaf-rot") {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "等待节点自动申请超时");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    enroll::approve_node(&nodes_path, "leaf-rot").unwrap();
    wait_online_within(hub_addr, "old-token", "leaf-rot", Duration::from_secs(6)).await;

    // 模拟 `abx hub revoke` 轮换 hub token。
    std::fs::write(&hub_config, "[node]\nnetwork_token = \"new-token\"\n").unwrap();
    // hub 在 5 秒内断开旧连接，节点清空旧 token 并用 node_key 自动重新获取新 token。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    loop {
        let config = Config::parse(&std::fs::read_to_string(&node_config).unwrap()).unwrap();
        if config.node.hubs[0].network_token == "new-token" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "等待节点重新入网写入新 token 超时");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    wait_online_within(hub_addr, "new-token", "leaf-rot", Duration::from_secs(3)).await;
    node_task.abort();
    hub_task.abort();
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "集成测试覆盖 allowlist 授权、grant 复用、身份拒绝与实时撤销全链路"
)]
async fn chrome_allowlist_issues_single_use_grant_and_rejects_untrusted_sources() {
    let dir = tempfile::tempdir().unwrap();
    let (echo_addr, echo_task) = echo_server().await;
    let allowed = vec![echo_addr.port()];
    let (hub_addr, hub_task) = start_hub("hub", "secret", allowed.clone()).await;
    let node_config = dir.path().join("node.toml");
    let write_config = |allow_chrome: bool| {
        std::fs::write(
            &node_config,
            format!(
                "[remote]\nport = {}\n\n[node]\nid = \"leaf\"\nchrome_access = \"allowlist\"\n\n[[node.peers]]\nname = \"source\"\nhub = \"hub\"\nnode_id = \"source\"\nenabled = true\nsend_cookie = false\nallow_chrome = {allow_chrome}\n",
                echo_addr.port()
            ),
        )
        .unwrap();
    };
    write_config(true);
    let leaf_listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let leaf_addr = leaf_listener.local_addr().unwrap();
    let node_config_for_node = node_config.clone();
    let leaf_task = tokio::spawn(async move {
        let _ = serve_node_with_identity(
            leaf_listener,
            "leaf".to_string(),
            "secret".to_string(),
            Some(TEST_NODE_KEY.to_string()),
            Some(leaf_addr.to_string()),
            hub_addr,
            allowed,
            Some(node_config_for_node),
            None,
            std::future::pending::<()>(),
        )
        .await;
    });
    wait_online(hub_addr, "secret", "leaf").await;

    // 无 grant 直连被拒绝，并带有明确的 allowlist 提示。
    let resp = raw_exchange(
        leaf_addr,
        &NodeMessage::Connect {
            token: "secret".to_string(),
            source_node: String::new(),
            node_key: String::new(),
            target_port: echo_addr.port(),
            grant: None,
        },
    )
    .await;
    assert!(
        matches!(&resp, NodeMessage::Error { code: Some(ErrorCode::Forbidden), grant_required: Some(true), message } if message.contains("allowlist")),
        "期望 Forbidden allowlist 且带结构化 grant_required 标记，得到 {resp:?}"
    );

    // 携带身份走完整授权流程：直连失败 → 向 hub Authorize → 目标签发 grant → 重试成功。
    let stream = open_tunnel_with_identity(
        hub_addr,
        "secret",
        "source",
        TEST_NODE_KEY,
        "leaf",
        echo_addr.port(),
    )
    .await
    .unwrap();
    echo_roundtrip(stream, b"hello-allowlist").await;

    // 单独验证 grant 一次性：签发后使用成功，再次使用被拒绝。
    let auth = raw_exchange(
        hub_addr,
        &NodeMessage::Authorize {
            token: "secret".to_string(),
            source_node: "source".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
            target_node: "leaf".to_string(),
            target_port: echo_addr.port(),
        },
    )
    .await;
    let grant = match auth {
        NodeMessage::AuthorizeOk { grant, expires_in_secs } => {
            assert!(expires_in_secs > 0);
            grant
        }
        other => panic!("期望 AuthorizeOk，得到 {other:?}"),
    };
    // 其他已批准节点冒用 grant 会被拒绝，且不能烧毁合法来源的 grant。
    let stolen = raw_exchange(
        leaf_addr,
        &NodeMessage::Connect {
            token: "secret".to_string(),
            source_node: "fake".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
            target_port: echo_addr.port(),
            grant: Some(grant.clone()),
        },
    )
    .await;
    assert!(
        matches!(&stolen, NodeMessage::Error { code: Some(ErrorCode::Forbidden), message, .. } if message.contains("来源节点不匹配")),
        "跨来源冒用 grant 应被拒绝，得到 {stolen:?}"
    );
    // 同一节点伪造 node_key 同样被拒绝且不烧毁 grant。
    let forged_key = raw_exchange(
        leaf_addr,
        &NodeMessage::Connect {
            token: "secret".to_string(),
            source_node: "source".to_string(),
            node_key: "wrong-key".to_string(),
            target_port: echo_addr.port(),
            grant: Some(grant.clone()),
        },
    )
    .await;
    assert!(
        matches!(&forged_key, NodeMessage::Error { code: Some(ErrorCode::Forbidden), message, .. } if message.contains("来源密钥校验失败")),
        "伪造 node_key 使用 grant 应被拒绝，得到 {forged_key:?}"
    );
    let mut stream = TcpStream::connect(leaf_addr).await.unwrap();
    write_message(
        &mut stream,
        &NodeMessage::Connect {
            token: "secret".to_string(),
            source_node: "source".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
            target_port: echo_addr.port(),
            grant: Some(grant.clone()),
        },
    )
    .await
    .unwrap();
    let reply = read_envelope(&mut stream).await.unwrap().unwrap();
    assert!(matches!(reply.message, NodeMessage::ConnectOk), "{reply:?}");
    echo_roundtrip(stream, b"grant-once").await;
    let reused = raw_exchange(
        leaf_addr,
        &NodeMessage::Connect {
            token: "secret".to_string(),
            source_node: "source".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
            target_port: echo_addr.port(),
            grant: Some(grant),
        },
    )
    .await;
    assert!(
        matches!(&reused, NodeMessage::Error { code: Some(ErrorCode::Forbidden), message, .. } if message.contains("无效或已过期")),
        "reused grant 应被拒绝，得到 {reused:?}"
    );

    // ListChrome 需要合法身份，且能探测目标策略与 Chrome 监听状态。
    let listed = raw_exchange(
        hub_addr,
        &NodeMessage::ListChrome {
            token: "secret".to_string(),
            source_node: "source".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
        },
    )
    .await;
    let nodes = match listed {
        NodeMessage::ListChromeOk { nodes } => nodes,
        other => panic!("期望 ListChromeOk，得到 {other:?}"),
    };
    let leaf = nodes.iter().find(|node| node.node_id == "leaf").expect("列表应包含 leaf");
    assert!(leaf.online);
    assert!(leaf.allowed);
    assert!(leaf.chrome_listening);
    assert_eq!(leaf.chrome_port, echo_addr.port());

    // 伪造/未登记身份会被拒绝。
    let wrong_key = raw_exchange(
        hub_addr,
        &NodeMessage::ListChrome {
            token: "secret".to_string(),
            source_node: "source".to_string(),
            node_key: "wrong-key".to_string(),
        },
    )
    .await;
    assert!(
        matches!(&wrong_key, NodeMessage::Error { code: Some(ErrorCode::InvalidIdentity), message, .. } if message.contains("身份密钥校验失败")),
        "错误 node_key 应被拒绝，得到 {wrong_key:?}"
    );
    let unregistered = raw_exchange(
        hub_addr,
        &NodeMessage::Authorize {
            token: "secret".to_string(),
            source_node: "ghost".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
            target_node: "leaf".to_string(),
            target_port: echo_addr.port(),
        },
    )
    .await;
    assert!(
        matches!(&unregistered, NodeMessage::Error { code: Some(ErrorCode::InvalidIdentity), message, .. } if message.contains("未在 hub 登记")),
        "未登记来源应被拒绝，得到 {unregistered:?}"
    );

    // 目标节点实时读取策略：关闭 allow_chrome 后已有来源也被拒绝。
    write_config(false);
    let denied = raw_exchange(
        hub_addr,
        &NodeMessage::Authorize {
            token: "secret".to_string(),
            source_node: "source".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
            target_node: "leaf".to_string(),
            target_port: echo_addr.port(),
        },
    )
    .await;
    assert!(
        matches!(&denied, NodeMessage::Error { code: Some(ErrorCode::Forbidden), message, .. } if message.contains("未允许节点")),
        "关闭 allow_chrome 后应拒绝，得到 {denied:?}"
    );
    let err = open_tunnel_with_identity(
        hub_addr,
        "secret",
        "source",
        TEST_NODE_KEY,
        "leaf",
        echo_addr.port(),
    )
    .await
    .expect_err("应拒绝连接");
    assert!(format!("{err:#}").contains("未允许节点"), "{err:#}");

    leaf_task.abort();
    hub_task.abort();
    echo_task.abort();
}

async fn spawn_allowlist_leaf(
    dir: &Path,
    hub_addr: SocketAddr,
    id: &str,
    advertise: String,
    allowed_ports: Vec<u16>,
) -> (SocketAddr, JoinHandle<()>) {
    let config_path = dir.join(format!("{id}.toml"));
    let remote_port = allowed_ports.first().copied().unwrap_or(9222);
    std::fs::write(
        &config_path,
        format!(
            "[remote]\nport = {remote_port}\n\n[node]\nid = \"{id}\"\nchrome_access = \"allowlist\"\n\n[[node.peers]]\nname = \"source\"\nhub = \"hub\"\nnode_id = \"source\"\nenabled = true\nsend_cookie = false\nallow_chrome = true\n"
        ),
    )
    .unwrap();
    let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let leaf_addr = listener.local_addr().unwrap();
    let node_id = id.to_string();
    let serve_id = node_id.clone();
    let handle = tokio::spawn(async move {
        let _ = serve_node_with_identity(
            listener,
            serve_id,
            "secret".to_string(),
            Some(TEST_NODE_KEY.to_string()),
            Some(advertise),
            hub_addr,
            allowed_ports,
            Some(config_path),
            None,
            std::future::pending::<()>(),
        )
        .await;
    });
    wait_online(hub_addr, "secret", &node_id).await;
    (leaf_addr, handle)
}

async fn spawn_allowlist_leaf_for_hub_source(
    dir: &Path,
    hub_addr: SocketAddr,
    id: &str,
    relay_only: bool,
    allowed_ports: Vec<u16>,
) -> (SocketAddr, JoinHandle<()>) {
    let config_path = dir.join(format!("{id}-hub-source.toml"));
    let remote_port = allowed_ports.first().copied().unwrap_or(9222);
    std::fs::write(
        &config_path,
        format!(
            "[remote]\nport = {remote_port}\n\n[node]\nid = \"{id}\"\nchrome_access = \"allowlist\"\n\n[[node.peers]]\nname = \"hub-self\"\nhub = \"hub\"\nnode_id = \"hub\"\nenabled = true\nsend_cookie = false\nallow_chrome = true\n"
        ),
    )
    .unwrap();
    let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let leaf_addr = listener.local_addr().unwrap();
    let advertise = if relay_only { "127.0.0.1:1".to_string() } else { leaf_addr.to_string() };
    let node_id = id.to_string();
    let serve_id = node_id.clone();
    let handle = tokio::spawn(async move {
        let _ = serve_node_with_identity(
            listener,
            serve_id,
            "secret".to_string(),
            Some(TEST_NODE_KEY.to_string()),
            Some(advertise),
            hub_addr,
            allowed_ports,
            Some(config_path),
            None,
            std::future::pending::<()>(),
        )
        .await;
    });
    wait_online(hub_addr, "secret", &node_id).await;
    (leaf_addr, handle)
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "集成测试覆盖 hub 自身作为客户端经 allowlist 直连/中继、身份伪造拒绝与 grant 绑定"
)]
async fn chrome_allowlist_accepts_hub_as_client_with_derived_key() {
    let dir = tempfile::tempdir().unwrap();
    let (echo_addr, echo_task) = echo_server().await;
    let allowed = vec![echo_addr.port()];
    let (hub_addr, hub_task) = start_hub("hub", "secret", allowed.clone()).await;
    let hub_key = enroll::derive_hub_node_key(TEST_HUB_ROOT_KEY, "hub");
    assert_eq!(enroll::key_hash(&hub_key), test_hub_key_hash("hub"));

    // hub 作为来源直连 allowlist 目标：自动 Authorize 拿到绑定 hub 密钥摘要的 grant 并消费成功。
    let (direct_addr, direct_task) =
        spawn_allowlist_leaf_for_hub_source(dir.path(), hub_addr, "leaf", false, allowed.clone())
            .await;

    let stream =
        open_tunnel_with_identity(hub_addr, "secret", "hub", &hub_key, "leaf", echo_addr.port())
            .await
            .unwrap();
    echo_roundtrip(stream, b"hub-direct").await;

    // hub 的 ListChrome 使用自身派生身份可通过校验，且不会列出 hub 自身。
    let listed = raw_exchange(
        hub_addr,
        &NodeMessage::ListChrome {
            token: "secret".to_string(),
            source_node: "hub".to_string(),
            node_key: hub_key.clone(),
        },
    )
    .await;
    let nodes = match listed {
        NodeMessage::ListChromeOk { nodes } => nodes,
        other => panic!("期望 ListChromeOk，得到 {other:?}"),
    };
    assert!(nodes.iter().all(|node| node.node_id != "hub"), "hub 查询应排除自身: {nodes:?}");
    let leaf = nodes.iter().find(|node| node.node_id == "leaf").expect("列表应包含 leaf");
    assert!(leaf.online && leaf.allowed && leaf.chrome_listening, "{leaf:?}");
    assert_eq!(leaf.chrome_port, echo_addr.port());

    // 空密钥/伪造密钥不能冒充 hub 本机身份。
    for bad_key in ["", "wrong-hub-key"] {
        let rejected = raw_exchange(
            hub_addr,
            &NodeMessage::ListChrome {
                token: "secret".to_string(),
                source_node: "hub".to_string(),
                node_key: bad_key.to_string(),
            },
        )
        .await;
        assert!(
            matches!(&rejected, NodeMessage::Error { code: Some(ErrorCode::InvalidIdentity), message, .. } if message.contains("hub 本机身份密钥校验失败")),
            "非法 hub 密钥应被拒绝，得到 {rejected:?}"
        );
    }

    // grant 绑定 hub 的派生密钥摘要：冒用/空密钥不成功且不烧毁 grant。
    let auth = raw_exchange(
        hub_addr,
        &NodeMessage::Authorize {
            token: "secret".to_string(),
            source_node: "hub".to_string(),
            node_key: hub_key.clone(),
            target_node: "leaf".to_string(),
            target_port: echo_addr.port(),
        },
    )
    .await;
    let grant = match auth {
        NodeMessage::AuthorizeOk { grant, expires_in_secs } => {
            assert!(expires_in_secs > 0);
            grant
        }
        other => panic!("期望 AuthorizeOk，得到 {other:?}"),
    };
    for bad_key in ["", "wrong-hub-key"] {
        let forged = raw_exchange(
            direct_addr,
            &NodeMessage::Connect {
                token: "secret".to_string(),
                source_node: "hub".to_string(),
                node_key: bad_key.to_string(),
                target_port: echo_addr.port(),
                grant: Some(grant.clone()),
            },
        )
        .await;
        assert!(
            matches!(&forged, NodeMessage::Error { code: Some(ErrorCode::Forbidden), message, .. } if message.contains("来源密钥校验失败")),
            "伪造 hub 密钥消费 grant 应被拒绝，得到 {forged:?}"
        );
    }
    let mut stream = TcpStream::connect(direct_addr).await.unwrap();
    write_message(
        &mut stream,
        &NodeMessage::Connect {
            token: "secret".to_string(),
            source_node: "hub".to_string(),
            node_key: hub_key.clone(),
            target_port: echo_addr.port(),
            grant: Some(grant.clone()),
        },
    )
    .await
    .unwrap();
    let reply = read_envelope(&mut stream).await.unwrap().unwrap();
    assert!(matches!(reply.message, NodeMessage::ConnectOk), "{reply:?}");
    echo_roundtrip(stream, b"hub-grant-once").await;
    let reused = raw_exchange(
        direct_addr,
        &NodeMessage::Connect {
            token: "secret".to_string(),
            source_node: "hub".to_string(),
            node_key: hub_key.clone(),
            target_port: echo_addr.port(),
            grant: Some(grant),
        },
    )
    .await;
    assert!(
        matches!(&reused, NodeMessage::Error { code: Some(ErrorCode::Forbidden), message, .. } if message.contains("无效或已过期")),
        "hub grant 也应一次性，得到 {reused:?}"
    );

    // hub 经中继访问不可直连的 allowlist leaf：同样使用派生 hub 身份自动获取 grant。
    let (_relay_addr, relay_task) =
        spawn_allowlist_leaf_for_hub_source(dir.path(), hub_addr, "fake", true, allowed).await;
    let stream =
        open_tunnel_with_identity(hub_addr, "secret", "hub", &hub_key, "fake", echo_addr.port())
            .await
            .unwrap();
    echo_roundtrip(stream, b"hub-relay").await;

    direct_task.abort();
    relay_task.abort();
    hub_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn chrome_allowlist_relay_path_binds_grant_to_source() {
    let dir = tempfile::tempdir().unwrap();
    let (echo_addr, echo_task) = echo_server().await;
    let allowed = vec![echo_addr.port()];
    let (hub_addr, hub_task) = start_hub("hub", "secret", allowed.clone()).await;
    let (_leaf_addr, leaf_task) =
        spawn_allowlist_leaf(dir.path(), hub_addr, "leaf", "127.0.0.1:1".to_string(), allowed)
            .await;

    // 签发 grant 后由其他已批准节点经中继冒用：目标节点拒绝且不烧毁合法来源的 grant。
    let auth = raw_exchange(
        hub_addr,
        &NodeMessage::Authorize {
            token: "secret".to_string(),
            source_node: "source".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
            target_node: "leaf".to_string(),
            target_port: echo_addr.port(),
        },
    )
    .await;
    let grant = match auth {
        NodeMessage::AuthorizeOk { grant, .. } => grant,
        other => panic!("期望 AuthorizeOk，得到 {other:?}"),
    };
    let stolen = raw_exchange(
        hub_addr,
        &NodeMessage::RelayOpen {
            token: "secret".to_string(),
            source_node: "fake".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
            target_node: "leaf".to_string(),
            target_port: echo_addr.port(),
            grant: Some(grant.clone()),
        },
    )
    .await;
    assert!(
        matches!(&stolen, NodeMessage::Error { message, .. } if message.contains("来源节点不匹配")),
        "跨来源经中继冒用 grant 应被拒绝，得到 {stolen:?}"
    );
    // 未烧毁的 grant 仍可被合法来源经中继消费。
    let valid = raw_exchange(
        hub_addr,
        &NodeMessage::RelayOpen {
            token: "secret".to_string(),
            source_node: "source".to_string(),
            node_key: TEST_NODE_KEY.to_string(),
            target_node: "leaf".to_string(),
            target_port: echo_addr.port(),
            grant: Some(grant),
        },
    )
    .await;
    assert!(
        matches!(&valid, NodeMessage::RelayOpenOk { .. }),
        "合法来源经中继应消费成功，得到 {valid:?}"
    );

    // 直连不可达时 open_tunnel_with_identity 走中继自动申请 grant 并连接成功。
    let stream = open_tunnel_with_identity(
        hub_addr,
        "secret",
        "source",
        TEST_NODE_KEY,
        "leaf",
        echo_addr.port(),
    )
    .await
    .unwrap();
    echo_roundtrip(stream, b"relay-grant").await;

    leaf_task.abort();
    hub_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn chrome_allowlist_refreshes_grant_after_direct_consume_loss() {
    let dir = tempfile::tempdir().unwrap();
    let (echo_addr, echo_task) = echo_server().await;
    let allowed = vec![echo_addr.port()];
    let (hub_addr, hub_task) = start_hub("hub", "secret", allowed.clone()).await;

    let proxy_listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let (leaf_addr, leaf_task) =
        spawn_allowlist_leaf(dir.path(), hub_addr, "leaf", proxy_addr.to_string(), allowed).await;

    // 代理拦截两次直连握手：第一次回传 allowlist 拒绝，第二次节点已消费 grant 并回 ConnectOk，
    // 代理丢弃该回包模拟直连回包丢失。
    let proxy_task = tokio::spawn(async move {
        for attempt in 0..2 {
            let (mut client, _) = proxy_listener.accept().await.unwrap();
            let mut leaf = TcpStream::connect(leaf_addr).await.unwrap();
            let req_line = read_line(&mut client).await.unwrap().expect("代理读取 Connect");
            leaf.write_all(req_line.as_bytes()).await.unwrap();
            leaf.write_all(b"\n").await.unwrap();
            leaf.flush().await.unwrap();
            let resp_line = read_line(&mut leaf).await.unwrap().expect("代理读取节点回包");
            if attempt == 0 {
                client.write_all(resp_line.as_bytes()).await.unwrap();
                client.write_all(b"\n").await.unwrap();
                client.flush().await.unwrap();
            } else {
                assert!(
                    resp_line.contains("\"type\":\"connect_ok\""),
                    "第二次直连应已消费 grant 并返回 ConnectOk，得到 {resp_line}"
                );
            }
        }
    });

    let stream = open_tunnel_with_identity(
        hub_addr,
        "secret",
        "source",
        TEST_NODE_KEY,
        "leaf",
        echo_addr.port(),
    )
    .await
    .unwrap();
    echo_roundtrip(stream, b"fresh-grant-after-direct-loss").await;
    proxy_task.await.unwrap();

    leaf_task.abort();
    hub_task.abort();
    echo_task.abort();
}

#[tokio::test]
async fn register_rejects_malformed_node_key_before_registry_lookup() {
    let (hub_addr, hub_task) = start_hub("hub", "secret", Vec::new()).await;
    let resp = raw_exchange(
        hub_addr,
        &NodeMessage::Register {
            node_uid: String::new(),
            token: "secret".to_string(),
            node_id: "source".to_string(),
            description: String::new(),
            node_key: "short".to_string(),
            listen_port: 7940,
            advertise: None,
            capabilities: Vec::new(),
        },
    )
    .await;
    assert!(
        matches!(&resp, NodeMessage::Error { code: Some(ErrorCode::InvalidIdentity), message, .. } if message.contains("过短")),
        "Register 应先校验 node_key 格式，得到 {resp:?}"
    );
    hub_task.abort();
}

#[tokio::test]
async fn enroll_requests_are_rate_limited_per_ip() {
    let (hub_addr, hub_task) = start_hub("hub", "secret", Vec::new()).await;
    for index in 0..30 {
        let resp = raw_exchange(
            hub_addr,
            &NodeMessage::Enroll {
                node_uid: String::new(),
                node_id: format!("rate-{index}"),
                description: String::new(),
                node_key: format!("{index:0>40}"),
                listen_port: 7940,
                advertise: None,
            },
        )
        .await;
        assert!(
            matches!(resp, NodeMessage::EnrollPending { .. }),
            "第 {index} 次 Enroll 应进入 pending，得到 {resp:?}"
        );
    }
    // 30 次合法 pending 申请不触发封禁（合法的退避重试/同 NAT 多节点不应被误封）。
    let still_allowed = raw_exchange(
        hub_addr,
        &NodeMessage::Enroll {
            node_uid: String::new(),
            node_id: "rate-30".to_string(),
            description: String::new(),
            node_key: "x".repeat(40),
            listen_port: 7940,
            advertise: None,
        },
    )
    .await;
    assert!(
        matches!(still_allowed, NodeMessage::EnrollPending { .. }),
        "合法申请不应被累计为失败封禁，得到 {still_allowed:?}"
    );

    // 格式非法的申请累计 30 次后触发严格限速（封禁 60s）。
    for index in 0..30 {
        let invalid = raw_exchange(
            hub_addr,
            &NodeMessage::Enroll {
                node_uid: String::new(),
                node_id: format!("bad/{index}"),
                description: String::new(),
                node_key: "x".repeat(40),
                listen_port: 7940,
                advertise: None,
            },
        )
        .await;
        assert!(
            matches!(&invalid, NodeMessage::EnrollRejected { message } if !message.contains("频繁")),
            "第 {index} 次非法 Enroll 应先返回格式错误，得到 {invalid:?}"
        );
    }
    let blocked = raw_exchange(
        hub_addr,
        &NodeMessage::Enroll {
            node_uid: String::new(),
            node_id: "rate-overflow".to_string(),
            description: String::new(),
            node_key: "x".repeat(40),
            listen_port: 7940,
            advertise: None,
        },
    )
    .await;
    assert!(
        matches!(&blocked, NodeMessage::EnrollRejected { message } if message.contains("频繁")),
        "非法申请超限后 Enroll 应被限速拒绝，得到 {blocked:?}"
    );
    hub_task.abort();
}

#[tokio::test]
async fn node_reloads_allowed_ports_and_fails_closed_on_invalid_config() {
    let dir = tempfile::tempdir().unwrap();
    let (echo_addr, echo_task) = echo_server().await;
    let (extra_addr, extra_task) = echo_server().await;
    let (hub_addr, hub_task) =
        start_hub("hub", "secret", vec![echo_addr.port(), extra_addr.port()]).await;
    let config_path = dir.path().join("node.toml");
    let write_config = |ports: &[u16]| {
        let list = ports.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
        std::fs::write(
            &config_path,
            format!(
                "[remote]\nport = {}\n\n[node]\nid = \"leaf\"\nchrome_access = \"all\"\nallowed_ports = [{}]\n",
                echo_addr.port(),
                list
            ),
        )
        .unwrap();
    };
    write_config(&[]);
    let leaf_listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let leaf_addr = leaf_listener.local_addr().unwrap();
    let node_config = config_path.clone();
    let leaf_task = tokio::spawn(async move {
        let _ = serve_node_with_identity(
            leaf_listener,
            "leaf".to_string(),
            "secret".to_string(),
            Some(TEST_NODE_KEY.to_string()),
            Some(leaf_addr.to_string()),
            hub_addr,
            vec![echo_addr.port()],
            Some(node_config),
            None,
            std::future::pending::<()>(),
        )
        .await;
    });
    wait_online(hub_addr, "secret", "leaf").await;

    let connect = |port: u16| async move {
        raw_exchange(
            leaf_addr,
            &NodeMessage::Connect {
                token: "secret".to_string(),
                source_node: "source".to_string(),
                node_key: TEST_NODE_KEY.to_string(),
                target_port: port,
                grant: None,
            },
        )
        .await
    };
    let denied = connect(extra_addr.port()).await;
    assert!(
        matches!(&denied, NodeMessage::Error { message, .. } if message.contains("不在允许转发列表")),
        "初始未允许端口应被拒绝，得到 {denied:?}"
    );

    // 运行期修改 [node].allowed_ports 后无需重启即生效。
    write_config(&[extra_addr.port()]);
    let allowed = connect(extra_addr.port()).await;
    assert!(matches!(allowed, NodeMessage::ConnectOk), "热更新后应放行，得到 {allowed:?}");

    write_config(&[]);
    let revoked = connect(extra_addr.port()).await;
    assert!(
        matches!(&revoked, NodeMessage::Error { message, .. } if message.contains("不在允许转发列表")),
        "再次移除端口后应拒绝，得到 {revoked:?}"
    );

    // 配置损坏时 fail-closed：即便启动时为 all 且端口原本可用，也拒绝新连接。
    std::fs::write(&config_path, "this is not valid toml = [").unwrap();
    let broken = connect(echo_addr.port()).await;
    assert!(
        matches!(&broken, NodeMessage::Error { .. }),
        "配置损坏应按 fail-closed 拒绝连接，得到 {broken:?}"
    );

    leaf_task.abort();
    hub_task.abort();
    echo_task.abort();
    extra_task.abort();
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "集成测试覆盖多 source 原生 cookie 同步的完整段落")]
async fn native_cookie_sync_pushes_multiple_sources_through_node_network() {
    use crate::cookie_sync::{
        ExportedCookie, default_source_path, push_snapshot_to, read_default_source,
        read_source_rows, serve_cookie_sink, source_sidecar_path,
    };

    let dir = tempfile::tempdir().unwrap();
    let sink_home = dir.path().join("sink-home");
    std::fs::create_dir_all(&sink_home).unwrap();
    let sink_listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let sink_addr = sink_listener.local_addr().unwrap();
    let sink_task = tokio::spawn(serve_cookie_sink(
        sink_listener,
        sink_home.clone(),
        None,
        vec!["secret".to_string()],
    ));

    let hub_listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let hub_addr = hub_listener.local_addr().unwrap();
    let nodes_path = dir.path().join("hub-nodes.json");
    let registry = approved_registry(&["sink-node"], Some(nodes_path));
    let hub_task = tokio::spawn(async move {
        let _ = serve_hub_with_registry(
            hub_listener,
            "hub".to_string(),
            "secret".to_string(),
            test_hub_key_hash("hub"),
            Some(hub_addr.to_string()),
            vec![sink_addr.port()],
            registry,
            None,
            std::future::pending::<()>(),
        )
        .await;
    });

    let node_listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let node_addr = node_listener.local_addr().unwrap();
    let node_task = tokio::spawn(async move {
        let _ = serve_node_with_identity(
            node_listener,
            "sink-node".to_string(),
            "secret".to_string(),
            Some(TEST_NODE_KEY.to_string()),
            Some(node_addr.to_string()),
            hub_addr,
            vec![sink_addr.port()],
            None,
            None,
            std::future::pending::<()>(),
        )
        .await;
    });
    wait_online_within(hub_addr, "secret", "sink-node", Duration::from_secs(3)).await;

    let mac1 = ExportedCookie {
        name: "sid".into(),
        value: "from-mac-1".into(),
        domain: ".example.com".into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        same_site: Some("Lax".into()),
        expiration_date: Some(1_900_000_000.0),
    };
    let mac2 = ExportedCookie { value: "from-mac-2".into(), ..mac1.clone() };

    let is_default = push_snapshot_to(
        hub_addr,
        "secret",
        "sink-node",
        sink_addr.port(),
        "mac-1",
        std::slice::from_ref(&mac1),
    )
    .await
    .unwrap();
    assert!(is_default);
    assert_eq!(read_default_source(&sink_home).as_deref(), Some("mac-1"));
    let rows = read_source_rows(&source_sidecar_path(&sink_home, "mac-1")).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].value, "from-mac-1");

    // 第二个 source 推同一个 sink：仍保存独立 sidecar，但默认 source 保持首个。
    let is_default = push_snapshot_to(
        hub_addr,
        "secret",
        "sink-node",
        sink_addr.port(),
        "mac-2",
        std::slice::from_ref(&mac2),
    )
    .await
    .unwrap();
    assert!(!is_default);
    assert_eq!(read_default_source(&sink_home).as_deref(), Some("mac-1"));
    let rows1 = read_source_rows(&source_sidecar_path(&sink_home, "mac-1")).unwrap();
    let rows2 = read_source_rows(&source_sidecar_path(&sink_home, "mac-2")).unwrap();
    assert_eq!(rows1[0].value, "from-mac-1");
    assert_eq!(rows2[0].value, "from-mac-2");
    assert!(default_source_path(&sink_home).exists());

    // 空快照也应替换该 source 的 sidecar（传播删除/退出登录）。
    push_snapshot_to(hub_addr, "secret", "sink-node", sink_addr.port(), "mac-2", &[])
        .await
        .unwrap();
    assert_eq!(read_source_rows(&source_sidecar_path(&sink_home, "mac-2")).unwrap().len(), 0);

    node_task.abort();
    hub_task.abort();
    sink_task.abort();
}

#[tokio::test]
async fn read_reply_diagnoses_incompatible_peers_without_accepting_their_replies() {
    for (frame, reason) in [
        (r#"{"type":"register_ok","node_id":"test"}"#, "缺少 req_id"),
        (r#"{"version":1,"type":"pong","req_id":"test"}"#, "协议版本 1"),
        (r#"{"version":99,"type":"other","node_key":"secret"}"#, "协议版本 99"),
    ] {
        let err = read_reply(&mut frame.as_bytes(), "test").await.unwrap_err().to_string();
        for fragment in [reason, "升级", "重启", "hub", "node"] {
            assert!(err.contains(fragment), "{err}");
        }
        assert!(!err.contains("secret"), "{err}");
    }

    let mut mismatch = br#"{"type":"pong","req_id":"wrong"}"#.as_slice();
    assert!(read_reply(&mut mismatch, "test").await.unwrap_err().to_string().contains("不匹配"));
    let mut matching = br#"{"type":"pong","req_id":"test"}"#.as_slice();
    assert_eq!(read_reply(&mut matching, "test").await.unwrap(), Some(NodeMessage::Pong));
}

#[tokio::test]
async fn hub_echoes_req_id_and_rejects_unknown_protocol_version() {
    let (addr, _hub) = start_hub("hub", "tok", vec![]).await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = NodeEnvelope::new(NodeMessage::Lookup {
        token: "tok".to_string(),
        node_id: "hub".to_string(),
    })
    .with_req_id("trace-123");
    write_envelope(&mut stream, &request).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(2), read_envelope(&mut stream))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(reply.version, NODE_PROTOCOL_VERSION);
    assert_eq!(reply.req_id.as_deref(), Some("trace-123"));
    assert!(matches!(reply.message, NodeMessage::LookupOk { online: true, .. }));

    let mut invalid = b"{\"version\":99,\"type\":\"ping\"}\n".as_slice();
    let err = read_envelope(&mut invalid).await.unwrap_err();
    assert!(format!("{err:#}").contains("不支持的节点协议版本"), "{err:#}");

    // 真实连接上 hub 会记录握手失败并直接关闭连接。
    let mut bad = TcpStream::connect(addr).await.unwrap();
    bad.write_all(b"{\"version\":99,\"type\":\"ping\"}\n").await.unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(2), read_envelope(&mut bad))
        .await
        .unwrap()
        .unwrap();
    assert!(closed.is_none(), "不支持的协议版本应被 hub 拒绝并断开");
}

#[tokio::test]
async fn late_relay_join_is_rejected_and_socket_closed() {
    let (addr, _hub) = start_hub("hub", "tok", vec![]).await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req_id = write_request(
        &mut stream,
        &NodeMessage::RelayJoin {
            token: "tok".to_string(),
            stream_id: "missing-stream".to_string(),
            node_id: "hub".to_string(),
        },
    )
    .await
    .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(2), read_reply(&mut stream, &req_id))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(
        reply,
        NodeMessage::Error { message, .. } if message.contains("不存在或已过期")
    ));
    let mut buf = [0_u8; 1];
    let read =
        tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await.unwrap().unwrap();
    assert_eq!(read, 0, "晚到的 RelayJoin 收到错误后连接应被关闭");
}

#[tokio::test]
async fn tcp_keepalive_can_be_enabled_on_node_network_streams() {
    let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let client = TcpStream::connect(addr).await.unwrap();
    let (server, _) = listener.accept().await.unwrap();
    configure_tcp_keepalive(&client, "test");
    configure_tcp_keepalive(&server, "test");
    assert!(socket2::SockRef::from(&client).keepalive().unwrap());
    assert!(socket2::SockRef::from(&server).keepalive().unwrap());
}
