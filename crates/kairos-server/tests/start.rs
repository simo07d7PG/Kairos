//! Starting and stopping a whole server, as the CLI and the app do.

use std::{net::SocketAddr, time::Duration};

use kairos_core::Config;
use kairos_server::{Listen, start};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

fn config(root: &std::path::Path) -> Config {
    let mut config = Config::default();
    config.paths.data_dir = Some(root.join("data"));
    config.tools.desktop = false;
    config.mcp.windows_registry = false;
    config
}

/// Minimal HTTP/1.1 GET; returns the status line and body.
async fn get(addr: SocketAddr, path: &str, token: Option<&str>) -> (String, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Connection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).await.expect("read");
    let (head, body) = response.split_once("\r\n\r\n").expect("response");
    (head.lines().next().unwrap_or("").to_owned(), body.to_owned())
}

#[tokio::test]
async fn starts_on_a_free_port_serves_and_shuts_down() {
    let temp = tempfile::tempdir().expect("temp dir");
    let server = start(&config(temp.path()), Listen::FreeLocalPort).await.expect("start");
    let addr = server.addr();
    assert!(addr.ip().is_loopback());
    assert_ne!(addr.port(), 0);

    let (base, rest) = server.url().split_once("/#token=").expect("url with token");
    assert_eq!(base, format!("http://127.0.0.1:{}", addr.port()));
    // `start` keeps a token file for the printed link and adds the guard secret to it.
    let (token, guard) = rest.split_once("&guard=").expect("url with the guard secret");
    assert!(token.len() >= 32 && guard.len() >= 32);
    assert_ne!(token, guard);

    let (status, _) = get(addr, "/healthz", None).await;
    assert!(status.contains("200"), "{status}");
    let (status, _) = get(addr, "/api/info", None).await;
    assert!(status.contains("401"), "{status}");
    // Not `/api/info` with the token: it looks for the key, which on Windows reads the owner's
    // credential store.
    let (status, body) = get(addr, "/api/usage", Some(token)).await;
    assert!(status.contains("200"), "{status}");
    assert!(body.contains("\"daily_limit_usd\""), "{body}");

    tokio::time::timeout(Duration::from_secs(10), server.shutdown())
        .await
        .expect("shutdown in time")
        .expect("clean shutdown");
    assert!(TcpStream::connect(addr).await.is_err());
}

#[tokio::test]
async fn two_free_port_servers_do_not_clash() {
    let first_dir = tempfile::tempdir().expect("temp dir");
    let second_dir = tempfile::tempdir().expect("temp dir");
    let first = start(&config(first_dir.path()), Listen::FreeLocalPort).await.expect("first");
    let second = start(&config(second_dir.path()), Listen::FreeLocalPort).await.expect("second");
    assert_ne!(first.addr().port(), second.addr().port());
    first.shutdown().await.expect("stop first");
    second.shutdown().await.expect("stop second");
}

#[tokio::test]
async fn a_busy_address_is_reported() {
    let temp = tempfile::tempdir().expect("temp dir");
    let first = start(&config(temp.path()), Listen::FreeLocalPort).await.expect("start");
    let other = tempfile::tempdir().expect("temp dir");
    let error = match start(&config(other.path()), Listen::Address(first.addr())).await {
        Ok(_) => panic!("the port is taken"),
        Err(error) => format!("{error:#}"),
    };
    assert!(error.contains("is Kairos already running?"), "{error}");
    first.shutdown().await.expect("stop");
}

#[tokio::test]
async fn run_until_stops_when_the_signal_fires() {
    let temp = tempfile::tempdir().expect("temp dir");
    let server = start(&config(temp.path()), Listen::FreeLocalPort).await.expect("start");
    let addr = server.addr();
    server.run_until(async {}).await.expect("stopped");
    assert!(TcpStream::connect(addr).await.is_err());
}

#[tokio::test]
async fn a_taken_preferred_port_falls_back_to_a_free_one() {
    let first_dir = tempfile::tempdir().expect("temp dir");
    let second_dir = tempfile::tempdir().expect("temp dir");
    let first = start(&config(first_dir.path()), Listen::FreeLocalPort).await.expect("first");
    let taken = first.addr().port();
    let second = start(&config(second_dir.path()), Listen::PreferredLocalPort(taken))
        .await
        .expect("falls back");
    assert_ne!(second.addr().port(), taken);
    assert!(second.addr().ip().is_loopback());
    first.shutdown().await.expect("stop first");

    // Free again, so it is used as asked.
    let third_dir = tempfile::tempdir().expect("temp dir");
    let third = start(&config(third_dir.path()), Listen::PreferredLocalPort(taken))
        .await
        .expect("preferred");
    assert_eq!(third.addr().port(), taken);
    third.shutdown().await.expect("stop third");
    second.shutdown().await.expect("stop second");
}
