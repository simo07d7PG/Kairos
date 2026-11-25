//! Remote access end to end: the listener (off by default, plain or TLS), pairing, device
//! cookies, what a paired device may do, revocation, rate limits and the audit log. The
//! remote side talks to a real listener over TCP; the PC side uses the router like the other
//! tests.

use std::{
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use kairos_core::{
    Config, DataDirs,
    agent::Settings,
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, RemoteConfig,
        RemoteTls, ShellApproval,
    },
    security,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, ClientFactory, TaskManager, route_table, router};
use rustls::{
    DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const GUARD: &str = "fedcba9876543210fedcba9876543210";

/// Tests that start runs take turns: "a task is running" is one flag for the whole process.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn settings() -> Settings {
    Settings {
        model: "claude-opus-5-5".to_owned(),
        effort: Effort::High,
        max_tokens: 64_000,
        max_turns: 10,
        refusal_fallback: false,
        shell_timeout: Duration::from_secs(60),
        shell_approval: ShellApproval::Auto,
        require_approval: vec![ApprovalCategory::Delete, ApprovalCategory::Send],
        per_task_usd: 5.0,
        daily_usd: 20.0,
        desktop_approval: DesktopApproval::AskOnce,
        sensitive_windows: vec![],
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 150_000,
        max_images: 20,
        memory_approval: MemoryApproval::Auto,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    }
}

struct Env {
    temp: tempfile::TempDir,
    app: Router,
    state: AppState,
    _mock: Option<MockServer>,
}

impl Env {
    fn new(replies: Vec<MockReply>) -> Self {
        Self::with_config(replies, Config::default())
    }

    fn with_config(replies: Vec<MockReply>, mut config: Config) -> Self {
        // A saved setting rebuilds the run settings from the config; a title request would
        // take a scripted reply meant for the conversation.
        config.llm.auto_title = false;
        let mock = if replies.is_empty() {
            None
        } else {
            Some(tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(MockServer::start(replies))
            }))
        };
        let base_url = mock.as_ref().map(|m| m.base_url.clone()).unwrap_or_default();
        let factory: ClientFactory = Arc::new(move || {
            let options = ClientOptions {
                base_url: base_url.clone(),
                max_retries: 0,
                initial_backoff: Duration::ZERO,
            };
            Client::new("test-key", options).map_err(|e| e.to_string())
        });
        let temp = tempfile::tempdir().expect("temp dir");
        fs::create_dir_all(temp.path().join("work")).expect("workdir");
        let dirs = DataDirs::new(temp.path().join("data"));
        dirs.ensure().expect("dirs");
        // The config file is the truth once a setting is saved, so it says the same.
        let config_file = temp.path().join("cfg").join("config.toml");
        fs::create_dir_all(config_file.parent().expect("parent")).expect("cfg dir");
        fs::write(&config_file, "[llm]\nauto_title = false\n").expect("config");
        let manager = TaskManager::new(
            settings(),
            Toolbox::default(),
            dirs,
            temp.path().join("work"),
            factory,
            5,
        )
        .with_desktop_support(None)
        .with_config(config, config_file);
        let state = AppState::new(manager, TOKEN.to_owned()).with_guard(GUARD.to_owned());
        Self { app: router(state.clone()), state, temp, _mock: mock }
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    fn workdir(&self) -> PathBuf {
        self.temp.path().join("work")
    }

    /// The PC's side: the router with the token and the guard.
    async fn pc(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header("X-Kairos-Guard", GUARD);
        let body = match body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let response =
            self.app.clone().oneshot(request.body(body).expect("request")).await.expect("response");
        let status = response.status();
        let bytes = response.into_body().collect().await.expect("body").to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// Turns the remote listener on at a free loopback port, through the settings screen's API.
    async fn enable(&self, tls: &str) -> Value {
        let (status, view) = self
            .pc(
                "PUT",
                "/api/remote/settings",
                Some(json!({"enabled": true, "bind": "127.0.0.1:0", "tls": tls})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{view}");
        view
    }

    fn addr(&self) -> SocketAddr {
        self.state.remote().listening().expect("the remote listener runs")
    }

    fn https(&self) -> bool {
        self.state.remote().fingerprint().is_some()
    }

    async fn remote(
        &self,
        method: &str,
        path: &str,
        extra: &[(&str, &str)],
        body: Option<&str>,
    ) -> Reply {
        let addr = self.addr();
        let host = format!("127.0.0.1:{}", addr.port());
        request(addr, self.https(), method, path, &host, extra, body.map(str::as_bytes)).await
    }

    /// Pairs a phone: a code from the PC, entered on the phone.
    async fn pair(&self, name: &str) -> Phone {
        let (status, shown) =
            self.pc("POST", "/api/remote/pairing", Some(json!({"host": "127.0.0.1"}))).await;
        assert_eq!(status, StatusCode::OK, "{shown}");
        let code = shown["code"].as_str().expect("code").to_owned();
        let reply = self
            .remote(
                "POST",
                "/api/pair",
                &[("Content-Type", "application/json")],
                Some(&json!({"code": code, "name": name}).to_string()),
            )
            .await;
        assert_eq!(reply.status, 201, "{}", reply.text());
        let set_cookie = reply.header("set-cookie").expect("a cookie");
        let cookie = set_cookie.split(';').next().expect("cookie pair").to_owned();
        let session = reply.json();
        Phone { cookie, csrf: session["csrf"].as_str().expect("csrf").to_owned() }
    }

    async fn phone_get(&self, phone: &Phone, path: &str) -> Reply {
        self.remote("GET", path, &[("Cookie", &phone.cookie)], None).await
    }

    async fn phone_send(&self, phone: &Phone, method: &str, path: &str, body: Value) -> Reply {
        self.remote(
            method,
            path,
            &[("Cookie", &phone.cookie), (CSRF, &phone.csrf), ("Content-Type", "application/json")],
            Some(&body.to_string()),
        )
        .await
    }

    async fn phone_wait(&self, phone: &Phone, id: &str, status: &str) -> Value {
        // Slower than the limiter's steady rate, as a page that polls would be.
        let mut last = String::new();
        for _ in 0..150 {
            let reply = self.phone_get(phone, &format!("/api/tasks/{id}")).await;
            let snapshot = reply.json();
            if snapshot["task"]["status"] == status {
                return snapshot;
            }
            last = format!("{} {}", reply.status, snapshot["task"]["status"]);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("task {id} did not reach {status} (last: {last})");
    }
}

const CSRF: &str = "X-Kairos-CSRF";

struct Phone {
    cookie: String,
    csrf: String,
}

// ---- a small HTTP/1.1 client that can speak TLS and record the certificate ----

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// SHA-256 fingerprint of the certificate the server presented, over TLS.
    seen_fingerprint: Option<String>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

#[derive(Debug)]
struct AcceptAny(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn fingerprint(der: &[u8]) -> String {
    let hex: Vec<String> = Sha256::digest(der).iter().map(|b| format!("{b:02X}")).collect();
    hex.join(":")
}

async fn connect(addr: SocketAddr, tls: bool) -> (Box<dyn Io>, Option<String>) {
    let tcp = TcpStream::connect(addr).await.expect("connect");
    if !tls {
        return (Box::new(tcp), None);
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAny(provider)))
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let name = ServerName::try_from("127.0.0.1").expect("name");
    let stream = connector.connect(name, tcp).await.expect("tls handshake");
    let seen = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .map(|cert| fingerprint(cert.as_ref()));
    (Box::new(stream), seen)
}

fn decode_chunked(mut body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(at) = body.windows(2).position(|w| w == b"\r\n") {
        let size =
            usize::from_str_radix(String::from_utf8_lossy(&body[..at]).trim(), 16).unwrap_or(0);
        body = &body[at + 2..];
        if size == 0 || body.len() < size {
            out.extend_from_slice(&body[..body.len().min(size)]);
            break;
        }
        out.extend_from_slice(&body[..size]);
        body = body.get(size + 2..).unwrap_or(&[]);
    }
    out
}

fn parse_reply(raw: &[u8], seen_fingerprint: Option<String>) -> Reply {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("a complete response head");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .expect("status");
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .collect();
    let body = &raw[split + 4..];
    let chunked = headers.iter().any(|(key, value)| {
        key.eq_ignore_ascii_case("transfer-encoding") && value.contains("chunked")
    });
    let body = if chunked { decode_chunked(body) } else { body.to_vec() };
    Reply { status, headers, body, seen_fingerprint }
}

fn request_bytes(
    method: &str,
    path: &str,
    host: &str,
    extra: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Vec<u8> {
    let mut text = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    for (name, value) in extra {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = body {
        text.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    text.push_str("\r\n");
    let mut bytes = text.into_bytes();
    if let Some(body) = body {
        bytes.extend_from_slice(body);
    }
    bytes
}

async fn request(
    addr: SocketAddr,
    tls: bool,
    method: &str,
    path: &str,
    host: &str,
    extra: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Reply {
    let (mut io, seen) = connect(addr, tls).await;
    io.write_all(&request_bytes(method, path, host, extra, body)).await.expect("write");
    let mut raw = Vec::new();
    // The server closes after answering (Connection: close); a TLS stream may end abruptly.
    let _ = io.read_to_end(&mut raw).await;
    parse_reply(&raw, seen)
}

// ---- off by default ----

#[tokio::test(flavor = "multi_thread")]
async fn nothing_listens_beyond_loopback_until_remote_access_is_turned_on() {
    let env = Env::new(vec![]);
    assert!(!Config::default().remote.enabled);
    assert!(env.state.remote().listening().is_none());
    let (status, view) = env.pc("GET", "/api/remote", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["enabled"], false);
    assert!(view["listening"].is_null());
    assert_eq!(view["tls"], "self_signed");
    assert!(view["devices"].as_array().expect("devices").is_empty());
    // The default bind is a separate port on all interfaces, used only once enabled.
    assert_eq!(view["bind"], "0.0.0.0:7879");
    // Applying a disabled config starts nothing.
    env.state.apply_remote(&RemoteConfig::default()).await;
    assert!(env.state.remote().listening().is_none());
    // The PC's own router has no pairing route: pairing exists only on the remote listener.
    let (status, _) = env.pc("POST", "/api/pair", Some(json!({"code": "12345678"}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_it_on_and_off_applies_at_once_and_is_saved() {
    let env = Env::new(vec![]);
    let view = env.enable("off").await;
    assert_eq!(view["enabled"], true);
    assert!(view["listening"].as_str().expect("listening").starts_with("127.0.0.1:"));
    assert!(view["fingerprint"].is_null(), "plain HTTP has no certificate");
    let addr = env.addr();
    let reply = env.remote("GET", "/healthz", &[], None).await;
    assert_eq!(reply.status, 200);

    let saved = fs::read_to_string(env.temp.path().join("cfg").join("config.toml")).expect("saved");
    assert!(saved.contains("[remote]") && saved.contains("enabled = true"), "{saved}");
    assert!(saved.contains("tls = \"off\""), "{saved}");

    let (status, view) =
        env.pc("PUT", "/api/remote/settings", Some(json!({"enabled": false}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["enabled"], false);
    assert!(view["listening"].is_null());
    assert!(TcpStream::connect(addr).await.is_err(), "the port is closed again");
    // The decision is recorded in the security log.
    let logged: Vec<String> = security::recent(&env.data(), 20)
        .into_iter()
        .filter(|entry| entry.event == "remote")
        .flat_map(|entry| entry.files)
        .collect();
    assert!(logged.iter().any(|line| line.contains("켬")), "{logged:?}");
    assert!(logged.iter().any(|line| line.contains("끔")), "{logged:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_are_validated_and_need_the_guard() {
    let env = Env::new(vec![]);
    let (status, body) = env
        .pc("PUT", "/api/remote/settings", Some(json!({"bind": "not an address", "tls": "plain"})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["fields"]["remote.bind"].is_string() && body["fields"]["remote.tls"].is_string());
    // The loopback port is taken by the PC's own listener setting.
    let (status, body) = env
        .pc("PUT", "/api/remote/settings", Some(json!({"enabled": true, "bind": "0.0.0.0:7878"})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["fields"]["remote.bind"].is_string());
    let (status, _) =
        env.pc("PUT", "/api/remote/settings", Some(json!({"hosts": ["bad host"]}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Nothing was written.
    let saved = fs::read_to_string(env.temp.path().join("cfg").join("config.toml")).expect("file");
    assert!(!saved.contains("remote"), "{saved}");

    // Without the guard secret the PC's own router refuses (a command on this computer
    // cannot turn remote access on with only the token file).
    let request = Request::builder()
        .method("PUT")
        .uri("/api/remote/settings")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"enabled": true}).to_string()))
        .expect("request");
    let response = env.app.clone().oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(env.state.remote().listening().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_busy_port_is_reported_not_fatal() {
    let env = Env::new(vec![]);
    let held = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let taken = held.local_addr().expect("addr");
    let (status, view) = env
        .pc(
            "PUT",
            "/api/remote/settings",
            Some(json!({"enabled": true, "bind": taken.to_string(), "tls": "off"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(view["listening"].is_null());
    assert!(view["error"].as_str().expect("an error message").contains("쓸 수 없습니다"));
}

// ---- TLS ----

#[tokio::test(flavor = "multi_thread")]
async fn the_listener_serves_https_with_a_certificate_whose_fingerprint_is_shown() {
    let env = Env::new(vec![]);
    let view = env.enable("self_signed").await;
    let shown = view["fingerprint"].as_str().expect("a fingerprint").to_owned();
    assert_eq!(shown.len(), 95);

    // A real TLS round trip to the listener: the certificate it presents is the one shown.
    let reply = env.remote("GET", "/healthz", &[], None).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.seen_fingerprint.as_deref(), Some(shown.as_str()));
    assert!(reply.text().contains("\"kairos\""));
    // HSTS is not sent for a self-signed certificate: it could never be accepted again.
    assert!(reply.header("strict-transport-security").is_none());

    // A restart of the listener keeps the certificate.
    env.enable("self_signed").await;
    let again = env.remote("GET", "/healthz", &[], None).await;
    assert_eq!(again.seen_fingerprint.as_deref(), Some(shown.as_str()));

    // Plain HTTP to a TLS port gets no answer.
    let mut tcp = TcpStream::connect(env.addr()).await.expect("connect");
    tcp.write_all(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await.expect("write");
    let mut raw = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), tcp.read_to_end(&mut raw)).await;
    assert!(!String::from_utf8_lossy(&raw).contains("200 OK"));

    // Rotation: the next connection sees a different certificate, and the screen follows.
    let (status, rotated) = env.pc("POST", "/api/remote/certificate/rotate", None).await;
    assert_eq!(status, StatusCode::OK);
    let fresh = rotated["fingerprint"].as_str().expect("fingerprint").to_owned();
    assert_ne!(fresh, shown);
    let after = env.remote("GET", "/healthz", &[], None).await;
    assert_eq!(after.seen_fingerprint.as_deref(), Some(fresh.as_str()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paired_phone_gets_a_secure_cookie_over_tls() {
    let env = Env::new(vec![]);
    env.enable("self_signed").await;
    let phone = env.pair("내 폰").await;
    let (status, shown) = env.pc("GET", "/api/remote", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown["devices"][0]["name"], "내 폰");
    // Look at the cookie the phone was given.
    let (status, code) =
        env.pc("POST", "/api/remote/pairing", Some(json!({"host": "127.0.0.1"}))).await;
    assert_eq!(status, StatusCode::OK);
    let reply = env
        .remote(
            "POST",
            "/api/pair",
            &[("Content-Type", "application/json")],
            Some(&json!({"code": code["code"]}).to_string()),
        )
        .await;
    let cookie = reply.header("set-cookie").expect("cookie");
    for part in ["HttpOnly", "SameSite=Strict", "Secure", "Path=/"] {
        assert!(cookie.contains(part), "{part} in {cookie}");
    }
    assert!(phone.cookie.starts_with("kairos_device="));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_certificate_the_user_supplies_is_used_and_adds_hsts() {
    let env = Env::new(vec![]);
    let made = rcgen::generate_simple_self_signed(vec!["pc.example".to_owned()]).expect("cert");
    let dir = env.temp.path().join("tls");
    fs::create_dir_all(&dir).expect("dir");
    let (cert_path, key_path) = (dir.join("c.pem"), dir.join("k.pem"));
    fs::write(&cert_path, made.cert.pem()).expect("cert");
    fs::write(&key_path, made.signing_key.serialize_pem()).expect("key");
    let (status, view) = env
        .pc(
            "PUT",
            "/api/remote/settings",
            Some(json!({
                "enabled": true, "bind": "127.0.0.1:0", "tls": "files",
                "cert_file": cert_path.display().to_string(),
                "key_file": key_path.display().to_string(),
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["fingerprint"], fingerprint(made.cert.der().as_ref()).as_str());
    let reply = env.remote("GET", "/healthz", &[], None).await;
    assert_eq!(reply.seen_fingerprint, Some(fingerprint(made.cert.der().as_ref())));
    assert!(reply.header("strict-transport-security").is_some());
    // Rotation is for the certificate Kairos made itself.
    let (status, _) = env.pc("POST", "/api/remote/certificate/rotate", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_certificate_files_keep_the_listener_off_and_say_why() {
    let env = Env::new(vec![]);
    let dir = env.temp.path().join("tls");
    fs::create_dir_all(&dir).expect("dir");
    let junk = dir.join("junk.pem");
    fs::write(&junk, "not a certificate").expect("junk");
    let body = json!({
        "enabled": true, "bind": "127.0.0.1:0", "tls": "files",
        "cert_file": junk.display().to_string(),
        "key_file": junk.display().to_string(),
    });
    let (status, view) = env.pc("PUT", "/api/remote/settings", Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(view["listening"].is_null());
    assert!(view["error"].as_str().expect("error").contains("PEM"), "{view}");
    // Missing files.
    let body = json!({
        "cert_file": dir.join("none.pem").display().to_string(),
        "key_file": dir.join("none.key").display().to_string(),
    });
    let (_, view) = env.pc("PUT", "/api/remote/settings", Some(body)).await;
    assert!(view["error"].as_str().expect("error").contains("열 수 없습니다"), "{view}");
    // `files` without any file names is refused outright.
    let (status, _) =
        env.pc("PUT", "/api/remote/settings", Some(json!({"cert_file": "", "key_file": ""}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ---- pairing ----

#[tokio::test(flavor = "multi_thread")]
async fn pairing_gives_a_device_cookie_and_the_code_works_once() {
    let env = Env::new(vec![]);
    env.enable("off").await;
    let (status, shown) =
        env.pc("POST", "/api/remote/pairing", Some(json!({"host": "192.168.0.5"}))).await;
    assert_eq!(status, StatusCode::OK);
    let code = shown["code"].as_str().expect("code").to_owned();
    assert_eq!(code.len(), 8);
    assert!(shown["expires_in_secs"].as_u64().expect("ttl") <= 300);
    let port = env.addr().port();
    assert_eq!(shown["url"], format!("http://192.168.0.5:{port}/#pair={code}"));
    assert!(
        shown["qr_svg"].as_str().expect("svg").starts_with("<?xml")
            || shown["qr_svg"].as_str().expect("svg").contains("<svg")
    );

    // Not paired yet.
    let session = env.remote("GET", "/api/session", &[], None).await;
    assert_eq!(session.json()["paired"], false);
    assert_eq!(env.remote("GET", "/api/tasks", &[], None).await.status, 401);

    let body = json!({"code": code, "name": "내 폰"}).to_string();
    let json_header = [("Content-Type", "application/json")];
    let reply = env.remote("POST", "/api/pair", &json_header, Some(&body)).await;
    assert_eq!(reply.status, 201);
    let cookie = reply.header("set-cookie").expect("cookie");
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    // Plain HTTP (a VPN or tunnel does the encryption): no Secure flag, or browsers drop it.
    assert!(!cookie.contains("Secure"));
    let pair = cookie.split(';').next().expect("pair").to_owned();

    // The code is spent.
    let again = env.remote("POST", "/api/pair", &json_header, Some(&body)).await;
    assert_eq!(again.status, 400);
    // The PC's token is no way in on the remote listener; the cookie is.
    let with_token = env
        .remote("GET", "/api/tasks", &[("Authorization", &format!("Bearer {TOKEN}"))], None)
        .await;
    assert_eq!(with_token.status, 401);
    let with_cookie = env.remote("GET", "/api/tasks", &[("Cookie", &pair)], None).await;
    assert_eq!(with_cookie.status, 200);
    let session = env.remote("GET", "/api/session", &[("Cookie", &pair)], None).await.json();
    assert_eq!(session["paired"], true);
    assert_eq!(session["name"], "내 폰");
    assert!(session["csrf"].as_str().expect("csrf").len() >= 32);

    // The PC lists the device, and the secret is stored only as a hash.
    let (_, view) = env.pc("GET", "/api/remote", None).await;
    assert_eq!(view["devices"].as_array().expect("devices").len(), 1);
    assert!(view["pairing"].is_null(), "the code is gone from the screen");
    let secret = pair.split_once('=').expect("value").1.split_once('.').expect("shape").1;
    let stored = fs::read_to_string(env.data().join("remote").join("devices.json")).expect("file");
    assert!(!stored.contains(secret));
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_codes_lock_the_address_out_and_pairing_needs_a_code_from_the_pc() {
    let env = Env::new(vec![]);
    env.enable("off").await;
    let json_header = [("Content-Type", "application/json")];
    // No code was ever shown.
    let none = env
        .remote("POST", "/api/pair", &json_header, Some(&json!({"code": "12345678"}).to_string()))
        .await;
    assert_eq!(none.status, 400);
    assert!(none.json()["error"].as_str().expect("message").contains("PC"));

    let (_, shown) =
        env.pc("POST", "/api/remote/pairing", Some(json!({"host": "127.0.0.1"}))).await;
    let code = shown["code"].as_str().expect("code").to_owned();
    let wrong = if code == "00000000" { "11111111" } else { "00000000" };
    let mut locked = None;
    for attempt in 0..10 {
        let reply = env
            .remote("POST", "/api/pair", &json_header, Some(&json!({"code": wrong}).to_string()))
            .await;
        if reply.status == 429 {
            locked = Some((attempt, reply));
            break;
        }
        assert_eq!(reply.status, 400);
    }
    let (attempt, reply) = locked.expect("locked out");
    assert!(attempt <= 5, "locked after {attempt} wrong codes");
    assert!(reply.header("retry-after").is_some());
    // While locked even the right code is refused, so guessing gains nothing.
    let right = env
        .remote("POST", "/api/pair", &json_header, Some(&json!({"code": code}).to_string()))
        .await;
    assert_eq!(right.status, 429);
    assert!(
        env.pc("GET", "/api/remote", None).await.1["devices"].as_array().expect("d").is_empty()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_cannot_start_pairing_or_change_remote_settings() {
    let env = Env::new(vec![]);
    env.enable("off").await;
    let phone = env.pair("폰").await;
    for (method, path, body) in [
        ("POST", "/api/remote/pairing", json!({})),
        ("PUT", "/api/remote/settings", json!({"enabled": false})),
        ("GET", "/api/remote", json!(null)),
        ("DELETE", "/api/remote/devices", json!(null)),
        ("POST", "/api/remote/certificate/rotate", json!(null)),
    ] {
        let reply = env.phone_send(&phone, method, path, body).await;
        assert_eq!(reply.status, 403, "{method} {path}: {}", reply.text());
        assert!(reply.json()["error"].as_str().expect("message").contains("PC에서만"));
    }
    assert!(env.state.remote().listening().is_some());
    assert_eq!(
        env.pc("GET", "/api/remote", None).await.1["devices"].as_array().expect("d").len(),
        1
    );
}

// ---- who may call what ----

#[tokio::test(flavor = "multi_thread")]
async fn every_route_is_classified_and_pc_only_routes_are_refused_to_a_paired_phone() {
    let env = Env::new(vec![]);
    env.enable("off").await;
    let phone = env.pair("폰").await;
    let table = route_table();
    assert!(
        table.iter().filter(|rule| rule.remote).count()
            < table.iter().filter(|rule| !rule.remote).count()
    );
    let mut walked_remote = 0;
    for rule in table.iter().filter(|rule| rule.path != "/api/remote/sign-out") {
        let path = {
            let mut text = String::new();
            let mut in_param = false;
            for c in rule.path.chars() {
                match c {
                    '{' => {
                        in_param = true;
                        text.push('1');
                    }
                    '}' => in_param = false,
                    c if !in_param => text.push(c),
                    _ => {}
                }
            }
            text
        };
        let body = if rule.method == "PATCH" && rule.path == "/api/backlog/{id}" {
            json!({"status": "dismissed"})
        } else {
            json!({})
        };
        let reply = if rule.method == "GET" {
            env.phone_get(&phone, &path).await
        } else {
            env.phone_send(&phone, rule.method, &path, body).await
        };
        let refused = reply.status == 403
            && reply.json()["error"].as_str().is_some_and(|text| text.contains("PC에서만"));
        if rule.remote {
            assert!(!refused, "{} {} should be open to a phone", rule.method, rule.path);
            walked_remote += 1;
        } else {
            assert!(
                refused,
                "{} {} should be PC-only, got {}",
                rule.method, rule.path, reply.status
            );
        }
    }
    assert!(walked_remote >= 15);
    // A path nobody classified (not even a route) is no way around it.
    let unknown = env.phone_get(&phone, "/api/brand-new").await;
    assert_ne!(unknown.status, 200);
    // The phone is still paired after the walk.
    assert_eq!(env.phone_get(&phone, "/api/tasks").await.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_starts_a_task_but_not_with_its_own_folder_or_tools() {
    let _serial = SERIAL.lock().await;
    let env = Env::new(vec![MockReply::Stream(message_stream(
        vec![json!({"type": "text", "text": "Hello from the PC."})],
        "end_turn",
    ))]);
    env.enable("off").await;
    let phone = env.pair("내 폰").await;
    for body in [
        json!({"prompt": "x", "workdir": "C:/Windows"}),
        json!({"prompt": "x", "options": {"model": "claude-opus-5-5"}}),
    ] {
        let reply = env.phone_send(&phone, "POST", "/api/tasks", body).await;
        assert_eq!(reply.status, 403, "{}", reply.text());
    }
    let reply = env.phone_send(&phone, "POST", "/api/tasks", json!({"prompt": "Say hello"})).await;
    assert_eq!(reply.status, 201, "{}", reply.text());
    let id = reply.json()["id"].as_str().expect("id").to_owned();
    let done = env.phone_wait(&phone, &id, "completed").await;
    assert_eq!(done["task"]["prompt"], "Say hello");

    // The phone reads it, finds it, and sees no PC paths in /api/info.
    let list = env.phone_get(&phone, "/api/tasks").await.json();
    assert_eq!(list[0]["id"], id.as_str());
    let found = env.phone_get(&phone, "/api/search?q=hello").await;
    assert_eq!(found.status, 200);
    let info = env.phone_get(&phone, "/api/info").await.json();
    assert_eq!(info["data_dir"], "");
    assert_eq!(info["default_workdir"], "");
    let pc_info = env.pc("GET", "/api/info", None).await.1;
    assert!(!pc_info["data_dir"].as_str().expect("dir").is_empty());

    let audit = env.pc("GET", "/api/remote", None).await.1["audit"].clone();
    let actions: Vec<&str> =
        audit.as_array().expect("audit").iter().filter_map(|e| e["action"].as_str()).collect();
    assert!(actions.contains(&"task_start") && actions.contains(&"pair"), "{actions:?}");
    assert!(audit[0]["device"] == "내 폰" && audit[0]["time"].is_string());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_decides_approvals_once_and_cannot_make_rules() {
    let _serial = SERIAL.lock().await;
    let shell = |id: &str| {
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "tool_use", "id": id, "name": "shell", "input": {"command": "rm keep.txt"}}),
            ],
            "tool_use",
        ))
    };
    let said = |text: &str| {
        MockReply::Stream(message_stream(vec![json!({"type": "text", "text": text})], "end_turn"))
    };
    let report = kairos_llm::testing::report_reply;
    let env = Env::new(vec![
        shell("t1"),
        report(),
        said("Removed."),
        shell("t2"),
        report(),
        said("Kept it."),
    ]);
    fs::write(env.workdir().join("keep.txt"), "x").expect("file");
    env.enable("off").await;
    let phone = env.pair("내 폰").await;

    let created =
        env.phone_send(&phone, "POST", "/api/tasks", json!({"prompt": "delete keep.txt"})).await;
    let id = created.json()["id"].as_str().expect("id").to_owned();
    let waiting = env.phone_wait(&phone, &id, "waiting_approval").await;
    let request = waiting["events"]
        .as_array()
        .expect("events")
        .iter()
        .find(|e| e["type"] == "approval_requested")
        .expect("approval")["id"]
        .as_u64()
        .expect("id");
    let path = format!("/api/tasks/{id}/approvals/{request}");

    // "Always allow" and "allow for this conversation" are PC-only; the request keeps waiting.
    for remember in ["always", "task"] {
        let reply = env
            .phone_send(&phone, "POST", &path, json!({"approved": true, "remember": remember}))
            .await;
        assert_eq!(reply.status, 403, "{}", reply.text());
        assert!(reply.json()["error"].as_str().expect("message").contains("PC"));
    }
    assert_eq!(
        env.phone_get(&phone, &format!("/api/tasks/{id}")).await.json()["task"]["status"],
        "waiting_approval"
    );
    assert!(env.workdir().join("keep.txt").exists());

    // A plain allow works, once.
    let allowed = env.phone_send(&phone, "POST", &path, json!({"approved": true})).await;
    assert_eq!(allowed.status, 204);
    let done = env.phone_wait(&phone, &id, "completed").await;
    assert!(!env.workdir().join("keep.txt").exists());
    let resolved = done["events"]
        .as_array()
        .expect("events")
        .iter()
        .find(|e| e["type"] == "approval_resolved")
        .expect("resolved");
    assert_eq!(resolved["approved"], true);
    assert_eq!(resolved["via"], "내 폰", "the timeline names the device");
    assert!(resolved["remember"].is_null());
    let again = env.phone_send(&phone, "POST", &path, json!({"approved": true})).await;
    assert_eq!(again.status, 409);
    // No rule came out of it.
    let rules = env.pc("GET", "/api/rules", None).await.1;
    assert_eq!(rules.as_array().map(Vec::len), Some(0), "{rules}");

    // Denying works too.
    fs::write(env.workdir().join("keep.txt"), "x").expect("file");
    let second = env
        .phone_send(&phone, "POST", "/api/tasks", json!({"prompt": "delete keep.txt again"}))
        .await;
    let second_id = second.json()["id"].as_str().expect("id").to_owned();
    let waiting = env.phone_wait(&phone, &second_id, "waiting_approval").await;
    let request = waiting["events"]
        .as_array()
        .expect("events")
        .iter()
        .find(|e| e["type"] == "approval_requested")
        .expect("approval")["id"]
        .as_u64()
        .expect("id");
    let denied = env
        .phone_send(
            &phone,
            "POST",
            &format!("/api/tasks/{second_id}/approvals/{request}"),
            json!({"approved": false}),
        )
        .await;
    assert_eq!(denied.status, 204);
    let done = env.phone_wait(&phone, &second_id, "completed").await;
    assert!(env.workdir().join("keep.txt").exists());
    let resolved = done["events"]
        .as_array()
        .expect("events")
        .iter()
        .find(|e| e["type"] == "approval_resolved")
        .expect("resolved");
    assert_eq!(resolved["approved"], false);
    assert_eq!(resolved["via"], "내 폰");

    // Audit log and security log both have it, with the device name.
    let audit = env.pc("GET", "/api/remote", None).await.1["audit"].clone();
    let actions: Vec<&str> =
        audit.as_array().expect("audit").iter().filter_map(|e| e["action"].as_str()).collect();
    assert!(actions.contains(&"approve") && actions.contains(&"deny"), "{actions:?}");
    let logged: Vec<String> = security::recent(&env.data(), 50)
        .into_iter()
        .filter(|entry| entry.event == "remote")
        .flat_map(|entry| entry.files)
        .collect();
    assert!(
        logged.iter().any(|line| line.contains("내 폰") && line.contains("승인 허용")),
        "{logged:?}"
    );
    assert!(
        logged.iter().any(|line| line.contains("내 폰") && line.contains("승인 거부")),
        "{logged:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_answers_questions_and_stops_tasks() {
    let _serial = SERIAL.lock().await;
    let env = Env::new(vec![
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "tool_use", "id": "q1", "name": "ask_user", "input": {"question": "Which year?"}}),
            ],
            "tool_use",
        )),
        MockReply::Stream(message_stream(
            vec![
                json!({"type": "tool_use", "id": "q2", "name": "ask_user", "input": {"question": "And the month?"}}),
            ],
            "tool_use",
        )),
    ]);
    env.enable("off").await;
    let phone = env.pair("태블릿").await;
    let created = env.phone_send(&phone, "POST", "/api/tasks", json!({"prompt": "plan"})).await;
    let id = created.json()["id"].as_str().expect("id").to_owned();
    let waiting = env.phone_wait(&phone, &id, "waiting_answer").await;
    let request = waiting["events"]
        .as_array()
        .expect("events")
        .iter()
        .find(|e| e["type"] == "question_asked")
        .expect("question")["id"]
        .as_u64()
        .expect("id");
    let reply = env
        .phone_send(
            &phone,
            "POST",
            &format!("/api/tasks/{id}/answers/{request}"),
            json!({"answer": "2026"}),
        )
        .await;
    assert_eq!(reply.status, 204);
    let again = {
        // The second question arrives; stop the task from the phone.
        let mut snapshot = Value::Null;
        for _ in 0..150 {
            snapshot = env.phone_get(&phone, &format!("/api/tasks/{id}")).await.json();
            let asked = snapshot["events"]
                .as_array()
                .map(|events| events.iter().filter(|e| e["type"] == "question_asked").count())
                .unwrap_or(0);
            if asked == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        snapshot
    };
    let answered = again["events"]
        .as_array()
        .expect("events")
        .iter()
        .find(|e| e["type"] == "question_answered")
        .expect("answered");
    assert_eq!(answered["answer"], "2026");
    assert_eq!(answered["via"], "태블릿");
    let stop = env.phone_send(&phone, "POST", &format!("/api/tasks/{id}/stop"), json!(null)).await;
    assert_eq!(stop.status, 204, "{}", stop.text());
    env.phone_wait(&phone, &id, "stopped").await;
}

// ---- revocation, names, limits ----

#[tokio::test(flavor = "multi_thread")]
async fn revoking_a_device_ends_its_open_stream_and_its_token_at_once() {
    let _serial = SERIAL.lock().await;
    let env = Env::new(vec![MockReply::Stream(message_stream(
        vec![
            json!({"type": "tool_use", "id": "q", "name": "ask_user", "input": {"question": "Wait?"}}),
        ],
        "tool_use",
    ))]);
    env.enable("off").await;
    let phone = env.pair("폰").await;
    let other = env.pair("다른 폰").await;
    let created = env.phone_send(&phone, "POST", "/api/tasks", json!({"prompt": "go"})).await;
    let id = created.json()["id"].as_str().expect("id").to_owned();
    env.phone_wait(&phone, &id, "waiting_answer").await;

    // Open the event stream by hand and keep it open.
    let addr = env.addr();
    let host = format!("127.0.0.1:{}", addr.port());
    let (mut io, _) = connect(addr, false).await;
    let head = request_bytes(
        "GET",
        &format!("/api/tasks/{id}/events"),
        &host,
        &[("Cookie", &phone.cookie)],
        None,
    );
    io.write_all(&head).await.expect("write");
    let mut seen = Vec::new();
    let mut buffer = [0u8; 4096];
    while !String::from_utf8_lossy(&seen).contains("event: snapshot") {
        let n = tokio::time::timeout(Duration::from_secs(5), io.read(&mut buffer))
            .await
            .expect("the stream starts")
            .expect("read");
        assert!(n > 0, "the stream ended early");
        seen.extend_from_slice(&buffer[..n]);
    }
    assert!(String::from_utf8_lossy(&seen).contains("200 OK"));

    // Revoke from the PC: the stream closes.
    let device_id = env.pc("GET", "/api/remote", None).await.1["devices"]
        .as_array()
        .expect("devices")
        .iter()
        .find(|d| d["name"] == "폰")
        .expect("device")["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let (status, _) = env.pc("DELETE", &format!("/api/remote/devices/{device_id}"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let mut rest = Vec::new();
    let closed = tokio::time::timeout(Duration::from_secs(5), io.read_to_end(&mut rest)).await;
    assert!(closed.is_ok(), "the stream was closed");
    // The token no longer works; the other device is unaffected.
    assert_eq!(env.phone_get(&phone, "/api/tasks").await.status, 401);
    assert_eq!(env.phone_get(&other, "/api/tasks").await.status, 200);
    let session = env.remote("GET", "/api/session", &[("Cookie", &phone.cookie)], None).await;
    assert_eq!(session.json()["paired"], false);

    // Revoking all.
    let (status, _) = env.pc("DELETE", "/api/remote/devices", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(env.phone_get(&other, "/api/tasks").await.status, 401);
    assert!(
        env.pc("GET", "/api/remote", None).await.1["devices"].as_array().expect("d").is_empty()
    );
    let logged: Vec<String> = security::recent(&env.data(), 50)
        .into_iter()
        .filter(|entry| entry.event == "remote")
        .flat_map(|entry| entry.files)
        .collect();
    assert!(logged.iter().any(|line| line.contains("기기 해제")), "{logged:?}");
    // Stop the waiting task so the run ends.
    env.pc("POST", &format!("/api/tasks/{id}/stop"), None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_can_sign_itself_out_and_a_device_can_be_renamed() {
    let env = Env::new(vec![]);
    env.enable("off").await;
    let phone = env.pair("폰").await;
    let (_, view) = env.pc("GET", "/api/remote", None).await;
    let id = view["devices"][0]["id"].as_str().expect("id").to_owned();
    let (status, renamed) = env
        .pc("PATCH", &format!("/api/remote/devices/{id}"), Some(json!({"name": "거실 태블릿"})))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renamed["name"], "거실 태블릿");
    let session =
        env.remote("GET", "/api/session", &[("Cookie", &phone.cookie)], None).await.json();
    assert_eq!(session["name"], "거실 태블릿");
    let (status, _) =
        env.pc("PATCH", &format!("/api/remote/devices/{id}"), Some(json!({"name": "  "}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let out = env.phone_send(&phone, "POST", "/api/remote/sign-out", json!(null)).await;
    assert_eq!(out.status, 204);
    assert!(out.header("set-cookie").expect("cleared").contains("Max-Age=0"));
    assert_eq!(env.phone_get(&phone, "/api/tasks").await.status, 401);
    // On the PC the same route says it is for devices.
    let (status, _) = env.pc("POST", "/api/remote/sign-out", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_host_origin_and_csrf_checks_hold() {
    let env = Env::new(vec![]);
    env.enable("off").await;
    let (_, view) = env
        .pc("PUT", "/api/remote/settings", Some(json!({"hosts": ["pc.tailnet.example"]})))
        .await
        .clone();
    assert_eq!(view["hosts"][0], "pc.tailnet.example");
    let phone = env.pair("폰").await;
    let addr = env.addr();
    let port = addr.port();
    let ask = |host: String,
               extra: Vec<(&'static str, String)>,
               method: &'static str,
               body: Option<String>| async move {
        let extra: Vec<(&str, &str)> = extra.iter().map(|(k, v)| (*k, v.as_str())).collect();
        request(
            addr,
            false,
            method,
            "/api/tasks",
            &host,
            &extra,
            body.as_deref().map(str::as_bytes),
        )
        .await
    };

    // Host names: addresses, localhost and configured names pass; anything else is refused.
    for host in [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("pc.tailnet.example:{port}"),
        format!("[::1]:{port}"),
    ] {
        let reply = ask(host.clone(), vec![("Cookie", phone.cookie.clone())], "GET", None).await;
        assert_eq!(reply.status, 200, "{host}");
    }
    for host in [format!("evil.example:{port}"), "attacker.test".to_owned()] {
        let reply = ask(host.clone(), vec![("Cookie", phone.cookie.clone())], "GET", None).await;
        assert_eq!(reply.status, 421, "{host}");
    }

    // Changes need the CSRF value and a same-origin Origin.
    let host = format!("127.0.0.1:{port}");
    let body = json!({"prompt": "x", "workdir": "C:/x"}).to_string();
    let base = |extra: Vec<(&'static str, String)>| {
        let mut all =
            vec![("Cookie", phone.cookie.clone()), ("Content-Type", "application/json".to_owned())];
        all.extend(extra);
        all
    };
    // (A 403 from the capability check on `workdir` is fine for the passing cases: the point
    // is which 403 it is.)
    let missing = ask(host.clone(), base(vec![]), "POST", Some(body.clone())).await;
    assert_eq!(missing.status, 403);
    assert!(missing.json()["error"].as_str().expect("m").contains("확인하지 못했습니다"));
    let wrong =
        ask(host.clone(), base(vec![(CSRF_LOWER, "0".repeat(32))]), "POST", Some(body.clone()))
            .await;
    assert!(wrong.json()["error"].as_str().expect("m").contains("확인하지 못했습니다"));
    let foreign = ask(
        host.clone(),
        base(vec![(CSRF_LOWER, phone.csrf.clone()), ("Origin", "http://evil.example".to_owned())]),
        "POST",
        Some(body.clone()),
    )
    .await;
    assert_eq!(foreign.status, 403);
    assert!(foreign.json()["error"].as_str().expect("m").contains("다른 사이트"));
    let null_origin = ask(
        host.clone(),
        base(vec![(CSRF_LOWER, phone.csrf.clone()), ("Origin", "null".to_owned())]),
        "POST",
        Some(body.clone()),
    )
    .await;
    assert!(null_origin.json()["error"].as_str().expect("m").contains("다른 사이트"));
    // Right CSRF and a same-origin Origin get past both checks (and meet the capability rule).
    let fine = ask(
        host.clone(),
        base(vec![(CSRF_LOWER, phone.csrf.clone()), ("Origin", format!("http://{host}"))]),
        "POST",
        Some(body.clone()),
    )
    .await;
    assert!(fine.json()["error"].as_str().expect("m").contains("PC에서만"));
    // A CSRF value from another device is no good.
    let other = env.pair("다른 폰").await;
    let swapped =
        ask(host.clone(), base(vec![(CSRF_LOWER, other.csrf.clone())]), "POST", Some(body)).await;
    assert!(swapped.json()["error"].as_str().expect("m").contains("확인하지 못했습니다"));
}

const CSRF_LOWER: &str = "x-kairos-csrf";

#[tokio::test(flavor = "multi_thread")]
async fn responses_carry_security_headers() {
    let env = Env::new(vec![]);
    env.enable("off").await;
    let phone = env.pair("폰").await;
    let api = env.phone_get(&phone, "/api/tasks").await;
    assert_eq!(api.header("cache-control").as_deref(), Some("no-store"));
    assert_eq!(api.header("x-content-type-options").as_deref(), Some("nosniff"));
    assert_eq!(api.header("x-frame-options").as_deref(), Some("DENY"));
    assert_eq!(api.header("referrer-policy").as_deref(), Some("no-referrer"));
    // The page itself comes with the content security policy.
    let page = env.remote("GET", "/", &[], None).await;
    assert_eq!(page.status, 200);
    assert!(page.header("content-security-policy").expect("csp").contains("default-src 'self'"));
    assert!(page.header("strict-transport-security").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn floods_are_limited_per_address_and_per_device() {
    let env = Env::new(vec![]);
    env.enable("off").await;
    let phone = env.pair("폰").await;
    let mut limited = None;
    for _ in 0..400 {
        let reply = env.phone_get(&phone, "/api/tasks").await;
        if reply.status == 429 {
            limited = Some(reply);
            break;
        }
        assert_eq!(reply.status, 200);
    }
    let reply = limited.expect("a flood is limited");
    assert!(reply.header("retry-after").is_some());
    assert!(reply.json()["error"].is_string());

    // Repeated bad tokens lock the address out of guessing (a new environment: the limits
    // above belong to the first one).
    let fresh = Env::new(vec![]);
    fresh.enable("off").await;
    let mut statuses = Vec::new();
    for _ in 0..40 {
        statuses.push(
            fresh
                .remote("GET", "/api/tasks", &[("Cookie", "kairos_device=a.b")], None)
                .await
                .status,
        );
    }
    assert_eq!(statuses[0], 401);
    assert!(statuses.contains(&429), "{statuses:?}");
    // A paired device is not shut out by someone else's failures from the same address.
    let phone = fresh.pair("폰").await;
    assert_eq!(fresh.phone_get(&phone, "/api/tasks").await.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_from_a_phone_work_and_attachments_can_start_a_task() {
    let _serial = SERIAL.lock().await;
    let env = Env::new(vec![MockReply::Stream(message_stream(
        vec![json!({"type": "text", "text": "Got the file."})],
        "end_turn",
    ))]);
    env.enable("off").await;
    let phone = env.pair("폰").await;
    let upload = env
        .remote(
            "POST",
            "/api/uploads?name=note.txt",
            &[
                ("Cookie", &phone.cookie),
                (CSRF, &phone.csrf),
                ("Content-Type", "application/octet-stream"),
            ],
            Some("remember the milk"),
        )
        .await;
    assert_eq!(upload.status, 201, "{}", upload.text());
    let id = upload.json()["id"].as_str().expect("upload id").to_owned();
    let created = env
        .phone_send(&phone, "POST", "/api/tasks", json!({"prompt": "read it", "uploads": [id]}))
        .await;
    assert_eq!(created.status, 201, "{}", created.text());
    let task = created.json()["id"].as_str().expect("id").to_owned();
    let done = env.phone_wait(&phone, &task, "completed").await;
    assert_eq!(done["task"]["attachments"][0]["name"], "note.txt");
    let file = env.phone_get(&phone, &format!("/api/tasks/{task}/attachments/note.txt")).await;
    assert_eq!(file.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_backlog_can_be_read_answered_and_dismissed_but_not_edited() {
    let env = Env::new(vec![]);
    env.enable("off").await;
    let phone = env.pair("폰").await;
    let (status, item) = env.pc("POST", "/api/backlog", Some(json!({"title": "정리하기"}))).await;
    assert_eq!(status, StatusCode::CREATED, "{item}");
    let id = item["id"].as_str().expect("id").to_owned();
    let list = env.phone_get(&phone, "/api/backlog").await.json();
    assert_eq!(list[0]["title"], "정리하기");
    let edit = env
        .phone_send(&phone, "PATCH", &format!("/api/backlog/{id}"), json!({"title": "바꿈"}))
        .await;
    assert_eq!(edit.status, 403);
    let reopen = env
        .phone_send(&phone, "PATCH", &format!("/api/backlog/{id}"), json!({"status": "todo"}))
        .await;
    assert_eq!(reopen.status, 403);
    for forbidden in
        [("DELETE", format!("/api/backlog/{id}")), ("POST", format!("/api/backlog/{id}/start"))]
    {
        assert_eq!(env.phone_send(&phone, forbidden.0, &forbidden.1, json!({})).await.status, 403);
    }
    let dismissed = env
        .phone_send(&phone, "PATCH", &format!("/api/backlog/{id}"), json!({"status": "dismissed"}))
        .await;
    assert_eq!(dismissed.status, 200, "{}", dismissed.text());
}

#[tokio::test(flavor = "multi_thread")]
async fn old_configs_without_a_remote_section_load_and_leave_it_off() {
    let mut config = Config::from_toml_str("[server]\nbind = \"127.0.0.1:9000\"\n").expect("loads");
    assert_eq!(config.remote, RemoteConfig::default());
    assert!(!config.remote.enabled);
    config.remote.tls = RemoteTls::Off;
    let env = Env::with_config(vec![], config);
    assert!(env.state.remote().listening().is_none());
    // The path helper used by the test exists on every platform.
    let _: &Path = env.temp.path();
}

/// Browsers speak HTTP/2 over TLS, where the host travels as `:authority` and there is no
/// `Host` header; the origin and host checks must see it all the same.
#[tokio::test(flavor = "multi_thread")]
async fn the_origin_check_works_over_http2_like_a_browser() {
    let env = Env::new(vec![]);
    env.enable("self_signed").await;
    let port = env.addr().port();
    let base = format!("https://127.0.0.1:{port}");
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .no_proxy()
        .build()
        .expect("client");
    let (_, shown) =
        env.pc("POST", "/api/remote/pairing", Some(json!({"host": "127.0.0.1"}))).await;
    let paired = client
        .post(format!("{base}/api/pair"))
        .header("Origin", &base)
        .json(&json!({"code": shown["code"], "name": "브라우저"}))
        .send()
        .await
        .expect("pair");
    assert_eq!(paired.version(), reqwest::Version::HTTP_2, "the listener negotiated h2");
    assert_eq!(paired.status(), 201, "{:?}", paired.text().await);
    let cookie = paired
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .expect("cookie")
        .to_owned();
    let csrf =
        paired.json::<Value>().await.expect("json")["csrf"].as_str().expect("csrf").to_owned();
    let send = |origin: Option<String>| {
        let mut request = client
            .post(format!("{base}/api/tasks"))
            .header("Cookie", &cookie)
            .header("X-Kairos-CSRF", &csrf)
            .json(&json!({"prompt": "x", "workdir": "C:/x"}));
        if let Some(origin) = origin {
            request = request.header("Origin", origin);
        }
        async move { request.send().await.expect("send").text().await.expect("text") }
    };
    // Past the origin and CSRF checks, the capability rule is what refuses the folder.
    assert!(send(Some(base.clone())).await.contains("PC에서만"));
    assert!(send(Some("https://evil.example".to_owned())).await.contains("다른 사이트"));
    // The read path works over h2 too, with the cookie.
    let list = client
        .get(format!("{base}/api/tasks"))
        .header("Cookie", &cookie)
        .send()
        .await
        .expect("list");
    assert_eq!(list.status(), 200);
}
