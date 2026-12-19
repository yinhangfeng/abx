//! `abx relay`：TCP 双工端口转发（远端对外地址:9999 → agentcookie sink 127.0.0.1:9998）。

use std::future::Future;
use std::net::SocketAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use abx_core::net::HostPort;
use anyhow::{Context, Result, anyhow};
use tokio::net::{TcpListener, TcpStream};

/// 把 `HostPort` 解析为 `SocketAddr`（主机名通过系统解析器处理）。
///
/// # Errors
///
/// 主机无法解析或没有可用地址时返回错误。
pub async fn resolve_addr(addr: &HostPort) -> Result<SocketAddr> {
    let text = addr.to_string();
    let mut resolved =
        tokio::net::lookup_host(&text).await.with_context(|| format!("解析地址失败: {text}"))?;
    resolved.next().ok_or_else(|| anyhow!("地址 {text} 没有解析出任何 IP"))
}

fn log(message: &str) {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    eprintln!("[relay {secs}] {message}");
}

/// 监听 `listen` 并转发到 `target`，直到收到 SIGINT/SIGTERM。
///
/// # Errors
///
/// 地址解析或监听失败时返回错误。
pub async fn run(listen: &HostPort, target: &HostPort) -> Result<()> {
    let listen_addr = resolve_addr(listen).await?;
    let target_addr = resolve_addr(target).await?;
    let listener =
        TcpListener::bind(listen_addr).await.with_context(|| format!("监听 {listen} 失败"))?;
    log(&format!("监听 {listen} → {target}"));
    serve(listener, target_addr, shutdown_signal()).await
}

/// 转发循环：每入站连接启动一条到 `target` 的独立任务，单连接失败不影响进程。
///
/// `shutdown` 完成后停止 accept 并返回。
///
/// # Errors
///
/// 目前不会因单个连接出错而返回错误；保留 `Result` 以兼容未来的致命错误。
pub async fn serve<F>(listener: TcpListener, target: SocketAddr, shutdown: F) -> Result<()>
where
    F: Future<Output = ()>,
{
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => {
                log("收到退出信号，停止监听");
                break;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((inbound, peer)) => {
                        tokio::spawn(async move {
                            if let Err(err) = forward(inbound, target, peer).await {
                                log(&format!("连接 {peer} 处理失败: {err}"));
                            }
                        });
                    }
                    Err(err) => {
                        log(&format!("accept 失败: {err}"));
                    }
                }
            }
        }
    }
    Ok(())
}

async fn forward(inbound: TcpStream, target: SocketAddr, _peer: SocketAddr) -> Result<()> {
    let mut outbound =
        TcpStream::connect(target).await.with_context(|| format!("连接目标 {target} 失败"))?;
    let mut inbound = inbound;
    tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await.context("转发数据失败")?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                let _ = sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn echo_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = socket.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        if socket.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (addr, handle)
    }

    async fn start_relay(target: SocketAddr) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = serve(listener, target, std::future::pending::<()>()).await;
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn forwards_data_bidirectionally() {
        let (echo_addr, echo_handle) = echo_server().await;
        let (relay_addr, relay_handle) = start_relay(echo_addr).await;

        let mut client = TcpStream::connect(relay_addr).await.unwrap();
        client.write_all(b"hello relay").await.unwrap();
        let mut buf = [0u8; 11];
        client.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hello relay");

        // 同一连接上再来一轮，确认双向持续转发
        client.write_all(b"again!!!!!!").await.unwrap();
        client.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"again!!!!!!");

        relay_handle.abort();
        echo_handle.abort();
    }

    #[tokio::test]
    async fn survives_unreachable_target_then_recovers() {
        // 先占一个端口再释放，得到一个大概率空闲的端口作为目标
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let target_port = probe.local_addr().unwrap().port();
        drop(probe);
        let target: SocketAddr = format!("127.0.0.1:{target_port}").parse().unwrap();

        let (relay_addr, relay_handle) = start_relay(target).await;

        // 目标不可达：连接被关闭，但 relay 不退出
        let mut client = TcpStream::connect(relay_addr).await.unwrap();
        let _ = client.write_all(b"ping").await;
        let mut buf = [0u8; 4];
        let result = tokio::time::timeout(Duration::from_secs(2), client.read(&mut buf)).await;
        assert!(matches!(result, Ok(Ok(0) | Err(_))), "目标不可达时连接应被关闭: {result:?}");

        // 目标上线后，新连接应能正常转发
        let (echo_addr, echo_handle) = echo_server_on(target).await;
        assert_eq!(echo_addr, target);
        let mut client = TcpStream::connect(relay_addr).await.unwrap();
        client.write_all(b"back").await.unwrap();
        let mut buf = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(2), client.read_exact(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf, b"back");

        relay_handle.abort();
        echo_handle.abort();
    }

    async fn echo_server_on(addr: SocketAddr) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind(addr).await.unwrap();
        let local = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = socket.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        if socket.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (local, handle)
    }
}
