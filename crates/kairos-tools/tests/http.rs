//! Remote (streamable HTTP) servers and OAuth sign-in, against a fake MCP
//! server and a fake OAuth server running in this process. No real network.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use base64::Engine;
use kairos_tools::mcp::{
    ConnState, McpHub, ServerSpec, Transport,
    oauth::{self, BrowserOpener},
    vault::{MemoryVault, Vault, oauth_key},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Fake {
    base: String,
    deny: bool,
    wrong_state: bool,
    require_token: bool,
    /// Bearer values `/mcp` accepts (in addition to issued access tokens).
    static_tokens: HashSet<String>,
    expires_in: u64,
    refresh_ok: bool,
    codes: HashMap<String, (String, String)>,
    access_tokens: HashSet<String>,
    refresh_tokens: HashSet<String>,
    counter: u32,
    grants: Vec<String>,
    pkce_checked: usize,
    last_team_header: Option<String>,
    registrations: usize,
    /// The `client_id` of every authorization request.
    authorize_clients: Vec<String>,
    /// Whether each token request carried a client secret (as a form field or Basic auth).
    token_secrets: Vec<bool>,
}

type Shared = Arc<Mutex<Fake>>;

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, Fake> {
    shared.lock().expect("lock")
}

async fn start() -> Shared {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let shared: Shared =
        Arc::new(Mutex::new(Fake { base, expires_in: 3600, refresh_ok: true, ..Fake::default() }));
    let app = Router::new()
        .route("/mcp", any(mcp))
        .route("/.well-known/oauth-protected-resource", get(resource_metadata))
        .route("/.well-known/oauth-protected-resource/mcp", get(resource_metadata))
        .route("/.well-known/oauth-authorization-server", get(server_metadata))
        .route("/register", post(register))
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .with_state(shared.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    shared
}

fn json_response(status: StatusCode, value: Value) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], value.to_string()).into_response()
}

async fn resource_metadata(State(shared): State<Shared>) -> Response {
    let base = lock(&shared).base.clone();
    json_response(
        StatusCode::OK,
        json!({"resource": format!("{base}/mcp"), "authorization_servers": [base]}),
    )
}

async fn server_metadata(State(shared): State<Shared>) -> Response {
    let base = lock(&shared).base.clone();
    json_response(
        StatusCode::OK,
        json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "registration_endpoint": format!("{base}/register"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
        }),
    )
}

async fn register(State(shared): State<Shared>, body: Bytes) -> Response {
    lock(&shared).registrations += 1;
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    json_response(
        StatusCode::CREATED,
        json!({
            "client_id": "kairos-test-client",
            "redirect_uris": request["redirect_uris"],
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
        }),
    )
}

async fn authorize(
    State(shared): State<Shared>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let mut fake = lock(&shared);
    fake.authorize_clients.push(query.get("client_id").cloned().unwrap_or_default());
    let redirect = query.get("redirect_uri").cloned().unwrap_or_default();
    let state = query.get("state").cloned().unwrap_or_default();
    let location = if fake.deny {
        format!("{redirect}?error=access_denied&error_description=user+said+no&state={state}")
    } else {
        fake.counter += 1;
        let code = format!("code-{}", fake.counter);
        let challenge = query.get("code_challenge").cloned().unwrap_or_default();
        assert_eq!(query.get("code_challenge_method").map(String::as_str), Some("S256"));
        fake.codes.insert(code.clone(), (challenge, redirect.clone()));
        let state = if fake.wrong_state { "forged".to_owned() } else { state };
        format!("{redirect}?code={code}&state={state}")
    };
    (StatusCode::FOUND, [(header::LOCATION, location)], "").into_response()
}

async fn token(
    State(shared): State<Shared>,
    headers: axum::http::HeaderMap,
    axum::Form(form): axum::Form<HashMap<String, String>>,
) -> Response {
    let mut fake = lock(&shared);
    let basic = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("Basic "));
    fake.token_secrets.push(basic || form.contains_key("client_secret"));
    let grant = form.get("grant_type").cloned().unwrap_or_default();
    fake.grants.push(grant.clone());
    let invalid = || json_response(StatusCode::BAD_REQUEST, json!({"error": "invalid_grant"}));
    match grant.as_str() {
        "authorization_code" => {
            let Some((challenge, _)) = form.get("code").and_then(|code| fake.codes.remove(code))
            else {
                return invalid();
            };
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            let digest = Sha256::digest(verifier.as_bytes());
            let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
            if computed != challenge {
                return invalid();
            }
            fake.pkce_checked += 1;
        }
        "refresh_token" => {
            let known = form.get("refresh_token").is_some_and(|t| fake.refresh_tokens.remove(t));
            if !known || !fake.refresh_ok {
                return invalid();
            }
        }
        _ => return invalid(),
    }
    fake.counter += 1;
    let access = format!("access-{}", fake.counter);
    let refresh = format!("refresh-{}", fake.counter);
    fake.access_tokens.insert(access.clone());
    fake.refresh_tokens.insert(refresh.clone());
    json_response(
        StatusCode::OK,
        json!({
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": fake.expires_in,
            "refresh_token": refresh,
        }),
    )
}

fn unauthorized(base: &str) -> Response {
    let challenge =
        format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\"");
    let mut response = StatusCode::UNAUTHORIZED.into_response();
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_str(&challenge).expect("header"));
    response
}

async fn mcp(
    State(shared): State<Shared>,
    method: axum::http::Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    {
        let mut fake = lock(&shared);
        if fake.require_token {
            let bearer =
                headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
            let token = bearer.strip_prefix("Bearer ").unwrap_or("");
            if !(fake.access_tokens.contains(token) || fake.static_tokens.contains(token)) {
                return unauthorized(&fake.base.clone());
            }
        }
        fake.last_team_header =
            headers.get("x-team").and_then(|v| v.to_str().ok()).map(str::to_owned);
    }
    if method != axum::http::Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let message: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let Some(id) = message.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = match message["method"].as_str().unwrap_or("") {
        "initialize" => json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake-remote", "version": "1.0.0"},
        }),
        "tools/list" => json!({"tools": [
            {"name": "team", "description": "Returns the X-Team header.", "inputSchema": {"type": "object"},
             "annotations": {"readOnlyHint": true}},
        ]}),
        "tools/call" => {
            let team = lock(&shared).last_team_header.clone().unwrap_or_else(|| "(none)".into());
            json!({"content": [{"type": "text", "text": team}]})
        }
        _ => json!({}),
    };
    let mut response =
        json_response(StatusCode::OK, json!({"jsonrpc": "2.0", "id": id, "result": result}));
    response.headers_mut().insert("mcp-session-id", HeaderValue::from_static("session-1"));
    response
}

/// Plays the browser: follows the authorization address to the redirect.
struct TestBrowser;

impl BrowserOpener for TestBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        let url = url.to_owned();
        tokio::spawn(async move {
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("client");
            let response = client.get(&url).send().await.expect("authorize");
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .expect("redirect")
                .to_owned();
            let _ = client.get(location).send().await;
        });
        Ok(())
    }
}

/// A browser that never comes back.
struct AbsentBrowser;

impl BrowserOpener for AbsentBrowser {
    fn open(&self, _url: &str) -> Result<(), String> {
        Ok(())
    }
}

fn remote(fake: &Shared, oauth: bool) -> ServerSpec {
    let mut spec = ServerSpec::http("remote", &format!("{}/mcp", lock(fake).base));
    spec.oauth = oauth;
    spec
}

fn state(hub: &McpHub) -> ConnState {
    hub.status().remove(0).state
}

#[tokio::test]
async fn static_headers_reach_the_server() {
    let fake = start().await;
    let mut spec = remote(&fake, false);
    let Transport::Http { headers, .. } = &mut spec.transport else { unreachable!() };
    headers.insert("X-Team".into(), "kairos".into());
    let hub = McpHub::connect(vec![spec], TIMEOUT).await;
    assert_eq!(state(&hub), ConnState::Connected, "{:?}", hub.status());
    let result = hub.snapshot().call("mcp__remote__team", &json!({}), TIMEOUT).await.expect("call");
    assert_eq!(result.content[0]["text"], "kairos");
    assert!(hub.status()[0].signed_in.is_none());
    hub.shutdown().await;
}

#[tokio::test]
async fn a_static_bearer_header_is_accepted_and_a_wrong_one_is_reported() {
    let fake = start().await;
    {
        let mut inner = lock(&fake);
        inner.require_token = true;
        inner.static_tokens.insert("static-token".into());
    }
    let with = |value: &str| {
        let mut spec = remote(&fake, false);
        let Transport::Http { headers, .. } = &mut spec.transport else { unreachable!() };
        headers.insert("Authorization".into(), format!("Bearer {value}"));
        spec
    };
    let hub = McpHub::connect(vec![with("static-token")], TIMEOUT).await;
    assert_eq!(state(&hub), ConnState::Connected, "{:?}", hub.status());
    hub.shutdown().await;

    let hub = McpHub::connect(vec![with("wrong")], TIMEOUT).await;
    let ConnState::Failed(why) = state(&hub) else { panic!("{:?}", hub.status()) };
    assert!(why.contains("rejected"), "{why}");
    assert!(!why.contains("wrong"));
    hub.shutdown().await;

    // Without any header, a 401 means the server wants a sign-in.
    let hub = McpHub::connect(vec![remote(&fake, false)], TIMEOUT).await;
    assert!(matches!(state(&hub), ConnState::NeedsLogin(_)), "{:?}", hub.status());
    hub.shutdown().await;
}

#[tokio::test]
async fn a_server_that_does_not_exist_fails_with_a_reason() {
    let hub = McpHub::connect(
        vec![ServerSpec::http("remote", "http://127.0.0.1:9/mcp")],
        Duration::from_secs(10),
    )
    .await;
    assert!(matches!(state(&hub), ConnState::Failed(_)), "{:?}", hub.status());
}

async fn signed_in_hub(fake: &Shared, vault: Arc<MemoryVault>) -> McpHub {
    lock(fake).require_token = true;
    let hub = McpHub::new(vault);
    hub.apply(vec![remote(fake, true)]);
    hub.settle(TIMEOUT).await;
    assert!(matches!(state(&hub), ConnState::NeedsLogin(_)), "{:?}", hub.status());
    assert_eq!(hub.status()[0].signed_in, Some(false));
    hub.login("remote", Arc::new(TestBrowser), TIMEOUT).expect("starts");
    hub.settle_server("remote", TIMEOUT).await;
    hub
}

#[tokio::test]
async fn oauth_sign_in_with_pkce_stores_the_tokens_and_connects() {
    let fake = start().await;
    let vault = Arc::new(MemoryVault::new());
    let hub = signed_in_hub(&fake, vault.clone()).await;
    assert_eq!(state(&hub), ConnState::Connected, "{:?}", hub.status());
    assert_eq!(hub.status()[0].signed_in, Some(true));
    assert_eq!(hub.snapshot().tools().len(), 1);

    {
        let inner = lock(&fake);
        assert_eq!(inner.pkce_checked, 1, "the code was exchanged with the PKCE verifier");
        assert_eq!(inner.registrations, 1);
    }
    // The tokens are in the store, under one key per server, and nowhere else.
    assert_eq!(vault.keys(), [oauth_key("remote")]);
    let stored = vault.get(&oauth_key("remote")).expect("get").expect("stored");
    assert!(stored.contains("access-"));
    assert!(!format!("{:?}", hub.status()).contains("access-"));
    assert!(!format!("{hub:?}").contains("access-"));

    // A new process with the same store connects without asking again.
    let again = McpHub::new(vault.clone());
    again.apply(vec![remote(&fake, true)]);
    again.settle(TIMEOUT).await;
    assert_eq!(state(&again), ConnState::Connected, "{:?}", again.status());

    // Signing out removes the tokens and the connection.
    hub.logout("remote").expect("logout");
    assert!(matches!(state(&hub), ConnState::NeedsLogin(_)));
    assert!(vault.keys().is_empty());
    assert_eq!(hub.status()[0].signed_in, Some(false));
    assert!(hub.snapshot().is_empty());
    hub.shutdown().await;
    again.shutdown().await;
}

#[tokio::test]
async fn his_own_client_signs_in_without_registering_and_refreshes_with_its_secret() {
    let fake = start().await;
    {
        let mut inner = lock(&fake);
        inner.require_token = true;
        inner.expires_in = 1;
    }
    let vault = Arc::new(MemoryVault::new());
    let mut spec = remote(&fake, true);
    spec.oauth_client = Some(oauth::Client {
        id: "his-desktop-client".into(),
        secret: Some("his-client-secret".into()),
        scopes: vec!["mail.read".into()],
    });
    let hub = McpHub::new(vault.clone());
    hub.apply(vec![spec.clone()]);
    hub.settle(TIMEOUT).await;
    hub.login("remote", Arc::new(TestBrowser), TIMEOUT).expect("starts");
    hub.settle_server("remote", TIMEOUT).await;
    assert_eq!(state(&hub), ConnState::Connected, "{:?}", hub.status());
    {
        let inner = lock(&fake);
        assert_eq!(inner.registrations, 0, "no dynamic registration");
        assert_eq!(inner.authorize_clients, ["his-desktop-client"]);
        assert!(inner.token_secrets.iter().all(|sent| *sent), "{:?}", inner.token_secrets);
    }
    // A new process restores the sign-in and still refreshes with the secret.
    let again = McpHub::new(vault.clone());
    again.apply(vec![spec]);
    again.settle(TIMEOUT).await;
    assert_eq!(state(&again), ConnState::Connected, "{:?}", again.status());
    let (secrets, grants) = {
        let inner = lock(&fake);
        (inner.token_secrets.clone(), inner.grants.clone())
    };
    assert!(grants.iter().filter(|g| *g == "refresh_token").count() >= 1, "{grants:?}");
    assert!(secrets.iter().all(|sent| *sent), "{secrets:?}");
    // The secret is not printed.
    assert!(!format!("{:?}", hub.status()).contains("his-client-secret"));
    assert!(!format!("{hub:?}").contains("his-client-secret"));
    hub.shutdown().await;
    again.shutdown().await;
}

#[tokio::test]
async fn an_expired_access_token_is_refreshed_without_asking_the_user() {
    let fake = start().await;
    // Tokens that expire at once, so the first request has to refresh.
    lock(&fake).expires_in = 1;
    let vault = Arc::new(MemoryVault::new());
    let hub = signed_in_hub(&fake, vault.clone()).await;
    assert_eq!(state(&hub), ConnState::Connected, "{:?}", hub.status());
    let grants = lock(&fake).grants.clone();
    // Each token lives less than the refresh margin, so every request refreshes.
    assert_eq!(grants[0], "authorization_code");
    assert!(grants.len() >= 2 && grants[1..].iter().all(|g| g == "refresh_token"), "{grants:?}");
    // The refreshed tokens replaced the first ones in the store.
    let stored = vault.get(&oauth_key("remote")).expect("get").expect("stored");
    assert!(!stored.contains("access-1\""), "{stored}");
    let result = hub.snapshot().call("mcp__remote__team", &json!({}), TIMEOUT).await;
    assert!(result.is_ok(), "{result:?}");
    hub.shutdown().await;
}

#[tokio::test]
async fn a_rejected_refresh_token_asks_for_a_new_sign_in() {
    let fake = start().await;
    lock(&fake).expires_in = 1;
    let vault = Arc::new(MemoryVault::new());
    let hub = signed_in_hub(&fake, vault.clone()).await;
    assert_eq!(state(&hub), ConnState::Connected);
    hub.shutdown().await;

    // The server forgets the refresh tokens (revoked); the next start needs the user.
    lock(&fake).refresh_ok = false;
    let again = McpHub::new(vault);
    again.apply(vec![remote(&fake, true)]);
    again.settle(TIMEOUT).await;
    let ConnState::NeedsLogin(why) = state(&again) else { panic!("{:?}", again.status()) };
    assert!(why.contains("no longer works"), "{why}");
    again.shutdown().await;
}

#[tokio::test]
async fn a_refused_sign_in_reports_the_reason_and_stores_nothing() {
    let fake = start().await;
    lock(&fake).deny = true;
    let vault = Arc::new(MemoryVault::new());
    let hub = signed_in_hub(&fake, vault.clone()).await;
    let ConnState::NeedsLogin(why) = state(&hub) else { panic!("{:?}", hub.status()) };
    assert!(why.contains("refused") && why.contains("access_denied"), "{why}");
    assert!(vault.keys().is_empty());
    hub.shutdown().await;
}

#[tokio::test]
async fn a_redirect_with_the_wrong_state_is_not_accepted() {
    let fake = start().await;
    lock(&fake).wrong_state = true;
    let vault = Arc::new(MemoryVault::new());
    let hub = signed_in_hub(&fake, vault.clone()).await;
    let ConnState::NeedsLogin(why) = state(&hub) else { panic!("{:?}", hub.status()) };
    assert!(why.contains("sign-in failed"), "{why}");
    assert_eq!(lock(&fake).pkce_checked, 0, "no code was exchanged");
    assert!(vault.keys().is_empty());
    hub.shutdown().await;
}

#[tokio::test]
async fn a_sign_in_nobody_finishes_times_out_and_can_be_cancelled() {
    let fake = start().await;
    lock(&fake).require_token = true;
    let vault: Arc<dyn Vault> = Arc::new(MemoryVault::new());
    let hub = McpHub::new(vault);
    hub.apply(vec![remote(&fake, true)]);
    hub.settle(TIMEOUT).await;

    hub.login("remote", Arc::new(AbsentBrowser), Duration::from_millis(400)).expect("starts");
    // While waiting, the address is available for the user.
    let mut shown = None;
    for _ in 0..100 {
        if let ConnState::LoggingIn(Some(url)) = state(&hub) {
            shown = Some(url);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(shown.expect("address shown").contains("/authorize?"));
    hub.settle_server("remote", TIMEOUT).await;
    let ConnState::NeedsLogin(why) = state(&hub) else { panic!("{:?}", hub.status()) };
    assert!(why.contains("not finished in time"), "{why}");

    hub.login("remote", Arc::new(AbsentBrowser), TIMEOUT).expect("starts");
    tokio::time::sleep(Duration::from_millis(100)).await;
    hub.cancel_login("remote");
    let ConnState::NeedsLogin(why) = state(&hub) else { panic!("{:?}", hub.status()) };
    assert!(why.contains("cancelled"), "{why}");
    hub.shutdown().await;
}

#[tokio::test]
async fn sign_in_needs_a_credential_store_and_an_oauth_server() {
    let fake = start().await;
    let hub = McpHub::default();
    hub.apply(vec![remote(&fake, true)]);
    hub.settle(TIMEOUT).await;
    let error = hub.login("remote", Arc::new(AbsentBrowser), TIMEOUT).expect_err("no store");
    assert!(error.contains("credential store"), "{error}");

    let hub = McpHub::new(Arc::new(MemoryVault::new()));
    hub.apply(vec![remote(&fake, false)]);
    hub.settle(TIMEOUT).await;
    assert!(hub.login("remote", Arc::new(AbsentBrowser), TIMEOUT).is_err());
    assert!(hub.login("nothing", Arc::new(AbsentBrowser), TIMEOUT).is_err());
}

#[test]
fn redirects_are_read_from_the_request_target() {
    use oauth::{Redirect, parse_redirect};
    assert_eq!(
        parse_redirect(1234, "/callback?code=abc&state=xyz&iss=https%3A%2F%2Fa.test"),
        Redirect::Code {
            code: "abc".into(),
            state: "xyz".into(),
            issuer: Some("https://a.test".into())
        }
    );
    assert_eq!(
        parse_redirect(1234, "/callback?error=access_denied&error_description=no+thanks"),
        Redirect::Denied("access_denied: no thanks".into())
    );
    assert_eq!(parse_redirect(1234, "/favicon.ico"), Redirect::Other);
    assert_eq!(parse_redirect(1234, "/callbackx?code=1&state=2"), Redirect::Other);
    assert_eq!(parse_redirect(1234, "/callback?code=1"), Redirect::Other);
}
