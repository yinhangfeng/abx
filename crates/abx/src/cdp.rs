//! CDP 注入：通过浏览器级 WebSocket 发送 `Storage.setCookies`。

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use abx_core::cdp::{CDP_CHUNK_SIZE, CDP_CHUNK_TIMEOUT_SECS, state_cookies_to_cdp_params};
use abx_core::net::HostPort;
use abx_core::state::StateCookie;
use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

/// 一次注入的结果统计。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InjectionReport {
    /// 提交的 cookie 条数。
    pub total: usize,
    /// 成功收到响应的块数。
    pub chunks: usize,
    /// CDP 返回的 error 信息（不抛错，逐条记录）。
    pub errors: Vec<String>,
}

/// 注入器抽象：watch / inject 通过它注入，测试可替换为假实现。
pub trait CookieInjector: Send + Sync {
    /// 向目标（`ws://` URL 或 `http://host:port`）注入 `cookies`。
    fn inject<'a>(
        &'a self,
        target: &'a str,
        cookies: &'a [StateCookie],
    ) -> Pin<Box<dyn Future<Output = Result<InjectionReport>> + Send + 'a>>;
}

/// 真实注入器：解析 `http://` 端点后通过 WebSocket 注入。
#[derive(Debug, Clone, Copy, Default)]
pub struct CdpInjector;

impl CookieInjector for CdpInjector {
    fn inject<'a>(
        &'a self,
        target: &'a str,
        cookies: &'a [StateCookie],
    ) -> Pin<Box<dyn Future<Output = Result<InjectionReport>> + Send + 'a>> {
        Box::pin(async move {
            let ws_url = if target.starts_with("ws://") || target.starts_with("wss://") {
                target.to_string()
            } else {
                resolve_ws_url(target).await?
            };
            inject_cookies(&ws_url, cookies).await
        })
    }
}

/// 把 `ws://` / `wss://` 直接返回；`http://host:port` 时请求 `/json/version` 取 `webSocketDebuggerUrl`。
///
/// # Errors
///
/// 端点格式不支持、连接失败、响应无效或缺少 `webSocketDebuggerUrl` 时返回错误。
pub async fn resolve_ws_url(endpoint: &str) -> Result<String> {
    let endpoint = endpoint.trim();
    if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
        return Ok(endpoint.to_string());
    }
    let Some(rest) = endpoint.strip_prefix("http://") else {
        return Err(anyhow!(
            "不支持的 CDP 端点 `{endpoint}`（支持 ws://、wss:// 或 http://host:port）"
        ));
    };
    let host_port =
        HostPort::parse(rest).with_context(|| format!("解析 CDP 端点失败: {endpoint}"))?;
    let addr = host_port.to_string();
    let body_result = http_get(&addr, "/json/version").await;
    if let Ok(body) = &body_result
        && let Ok(value) = serde_json::from_str::<Value>(body.trim())
        && let Some(url) = value.get("webSocketDebuggerUrl").and_then(Value::as_str)
    {
        return Ok(url.to_string());
    }
    // Chrome 144+ 的 chrome://inspect 远程调试开关不再暴露 /json/version，只写
    // DevToolsActivePort；针对 loopback 端点用其中的浏览器级 WebSocket 路径兜底。
    if is_loopback_host(&host_port.host)
        && let Some(path) = crate::chrome_debug::devtools_ws_path(host_port.port)
    {
        return Ok(format!("ws://127.0.0.1:{}{path}", host_port.port));
    }
    let body = body_result?;
    let value: Value = serde_json::from_str(body.trim())
        .with_context(|| format!("/json/version 返回的不是 JSON: {}", truncate(&body, 200)))?;
    value
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| anyhow!("/json/version 响应缺少 webSocketDebuggerUrl"))
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// 向浏览器级 CDP WebSocket 注入 cookie（每 500 条分块，单块超时 15s）。
///
/// 空列表直接返回；CDP 返回 `error` 时记入 `errors` 并继续下一块；超时/连接失败返回错误。
///
/// # Errors
///
/// WebSocket 连接失败、发送失败、读取失败或等待响应超时时返回错误。
pub async fn inject_cookies(ws_url: &str, cookies: &[StateCookie]) -> Result<InjectionReport> {
    inject_cookies_with_timeout(ws_url, cookies, Duration::from_secs(CDP_CHUNK_TIMEOUT_SECS)).await
}

/// 同 [`inject_cookies`]，但可自定义单块超时（便于测试）。
///
/// # Errors
///
/// 同 [`inject_cookies`]。
pub async fn inject_cookies_with_timeout(
    ws_url: &str,
    cookies: &[StateCookie],
    chunk_timeout: Duration,
) -> Result<InjectionReport> {
    let params = state_cookies_to_cdp_params(cookies);
    if params.is_empty() {
        return Ok(InjectionReport::default());
    }
    let (mut ws, _response) = timeout(chunk_timeout, tokio_tungstenite::connect_async(ws_url))
        .await
        .map_err(|_| anyhow!("连接 CDP WebSocket 超时: {ws_url}"))?
        .with_context(|| format!("连接 CDP WebSocket 失败: {ws_url}"))?;
    let mut report = InjectionReport { total: params.len(), ..InjectionReport::default() };
    for (index, chunk) in params.chunks(CDP_CHUNK_SIZE).enumerate() {
        let id = u64::try_from(index).map_or(u64::MAX, |i| i.saturating_add(1));
        let request = serde_json::json!({
            "id": id,
            "method": "Storage.setCookies",
            "params": { "cookies": chunk },
        });
        ws.send(Message::Text(request.to_string().into()))
            .await
            .context("发送 Storage.setCookies 失败")?;
        let wait_result = timeout(chunk_timeout, async {
            loop {
                match ws.next().await {
                    Some(Ok(Message::Text(text))) => {
                        let value: Value =
                            serde_json::from_str(text.as_str()).with_context(|| {
                                format!("CDP 返回的文本不是 JSON: {}", truncate(text.as_str(), 200))
                            })?;
                        if value.get("id").and_then(Value::as_u64) == Some(id) {
                            return Ok::<Value, anyhow::Error>(value);
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = ws.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) => bail!("CDP 连接已关闭"),
                    Some(Ok(_)) => {}
                    Some(Err(err)) => return Err(anyhow!(err)).context("读取 CDP 响应失败"),
                    None => bail!("CDP 连接提前关闭"),
                }
            }
        })
        .await;
        let response = wait_result.map_err(|_| {
            anyhow!("等待 CDP 响应超时（{} 秒，块 id={id}）", chunk_timeout.as_secs_f64())
        })??;
        report.chunks += 1;
        if let Some(error) = response.get("error") {
            let message = error.get("message").and_then(Value::as_str).unwrap_or("未知 CDP 错误");
            report.errors.push(format!("块 {id}: {message}"));
        }
    }
    let _ = ws.close(None).await;
    Ok(report)
}

async fn http_get(addr: &str, path: &str) -> Result<String> {
    timeout(Duration::from_secs(5), async {
        let mut stream =
            TcpStream::connect(addr).await.with_context(|| format!("连接 {addr} 失败"))?;
        let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.context("发送 HTTP 请求失败")?;
        let mut buf: Vec<u8> = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut expected_total: Option<usize> = None;
        loop {
            if let Some(total) = expected_total
                && buf.len() >= total
            {
                break;
            }
            let n = stream.read(&mut tmp).await.context("读取 HTTP 响应失败")?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if expected_total.is_none()
                && let Some(pos) = find_subslice(&buf, b"\r\n\r\n")
            {
                let headers = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                if let Some(len) = headers.lines().find_map(|line| {
                    line.strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                }) {
                    expected_total = Some(pos + 4 + len);
                }
            }
        }
        let text = String::from_utf8_lossy(&buf).into_owned();
        let Some((_head, body)) = text.split_once("\r\n\r\n") else {
            bail!("无效的 HTTP 响应");
        };
        Ok(body.to_string())
    })
    .await
    .map_err(|_| anyhow!("请求 {addr}{path} 超时"))?
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use abx_core::state::SameSite;
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    fn cookie(i: usize) -> StateCookie {
        StateCookie {
            name: format!("c{i}"),
            value: "v".into(),
            domain: ".example.com".into(),
            path: "/".into(),
            expires: -1,
            size: 2,
            http_only: false,
            secure: true,
            session: true,
            same_site: Some(SameSite::Lax),
        }
    }

    enum Behavior {
        Ok,
        Error,
        Silent,
        EventThenOk,
    }

    async fn spawn_fake_cdp(behavior: Behavior) -> (String, tokio::task::JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let behavior = Arc::new(behavior);
        let handle = tokio::spawn(async move {
            let mut received: Vec<Value> = Vec::new();
            let Ok((stream, _)) = listener.accept().await else {
                return received;
            };
            let Ok(mut ws) = accept_async(stream).await else {
                return received;
            };
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(text) = msg else {
                    continue;
                };
                let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                    continue;
                };
                let id = value.get("id").and_then(Value::as_u64).unwrap_or(0);
                received.push(value);
                match *behavior {
                    Behavior::Ok => {
                        let reply = serde_json::json!({"id": id, "result": {}});
                        let _ = ws.send(Message::Text(reply.to_string().into())).await;
                    }
                    Behavior::Error => {
                        let reply =
                            serde_json::json!({"id": id, "error": {"code": -1, "message": "boom"}});
                        let _ = ws.send(Message::Text(reply.to_string().into())).await;
                    }
                    Behavior::Silent => {}
                    Behavior::EventThenOk => {
                        let event =
                            serde_json::json!({"method": "Runtime.consoleAPICalled", "params": {}});
                        let _ = ws.send(Message::Text(event.to_string().into())).await;
                        let reply = serde_json::json!({"id": id, "result": {}});
                        let _ = ws.send(Message::Text(reply.to_string().into())).await;
                    }
                }
            }
            received
        });
        (format!("ws://{addr}/devtools/browser/fake"), handle)
    }

    #[tokio::test]
    async fn injects_in_chunks_of_500() {
        let (ws_url, handle) = spawn_fake_cdp(Behavior::Ok).await;
        let cookies: Vec<StateCookie> = (0..1200).map(cookie).collect();
        let report = inject_cookies(&ws_url, &cookies).await.unwrap();
        assert_eq!(report.total, 1200);
        assert_eq!(report.chunks, 3);
        assert_eq!(report.errors.len(), 0);
        let received = handle.await.unwrap();
        let sizes: Vec<usize> =
            received.iter().map(|v| v["params"]["cookies"].as_array().unwrap().len()).collect();
        assert_eq!(sizes, vec![500, 500, 200]);
        assert_eq!(received[0]["method"], "Storage.setCookies");
        assert_eq!(received[0]["id"], 1);
        assert_eq!(received[1]["id"], 2);
    }

    #[tokio::test]
    async fn empty_cookie_list_does_not_connect() {
        let report = inject_cookies("ws://127.0.0.1:1/never", &[]).await.unwrap();
        assert_eq!(report, InjectionReport::default());
    }

    #[tokio::test]
    async fn cdp_error_is_recorded_not_returned_as_err() {
        let (ws_url, handle) = spawn_fake_cdp(Behavior::Error).await;
        let cookies: Vec<StateCookie> = (0..600).map(cookie).collect();
        let report = inject_cookies(&ws_url, &cookies).await.unwrap();
        assert_eq!(report.chunks, 2);
        assert_eq!(report.errors.len(), 2);
        assert!(report.errors[0].contains("boom"));
        let received = handle.await.unwrap();
        assert_eq!(received.len(), 2);
    }

    #[tokio::test]
    async fn ignores_unsolicited_events_until_matching_id() {
        let (ws_url, _handle) = spawn_fake_cdp(Behavior::EventThenOk).await;
        let report = inject_cookies(&ws_url, &[cookie(0)]).await.unwrap();
        assert_eq!(report.chunks, 1);
        assert_eq!(report.errors.len(), 0);
    }

    #[tokio::test]
    async fn timeout_waiting_for_response_is_an_error() {
        let (ws_url, _handle) = spawn_fake_cdp(Behavior::Silent).await;
        let err = inject_cookies_with_timeout(&ws_url, &[cookie(0)], Duration::from_millis(100))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("超时"), "{err:#}");
    }

    #[tokio::test]
    async fn resolve_ws_url_reads_json_version_over_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf).await.unwrap();
            let body = r#"{"Browser":"Chrome/1","webSocketDebuggerUrl":"ws://127.0.0.1:9222/devtools/browser/abc"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        let ws = resolve_ws_url(&format!("http://{addr}")).await.unwrap();
        assert_eq!(ws, "ws://127.0.0.1:9222/devtools/browser/abc");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resolve_ws_url_passthrough_and_rejects_unknown_scheme() {
        assert_eq!(
            resolve_ws_url("ws://127.0.0.1:9222/devtools/browser/x").await.unwrap(),
            "ws://127.0.0.1:9222/devtools/browser/x"
        );
        let err = resolve_ws_url("ftp://example.com").await.unwrap_err();
        assert!(format!("{err}").contains("不支持的 CDP 端点"));
    }
}
