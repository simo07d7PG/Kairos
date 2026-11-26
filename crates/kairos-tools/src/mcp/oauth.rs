//! OAuth sign-in for remote MCP servers.
//!
//! `rmcp` supplies discovery, dynamic client registration, PKCE, the state
//! check, the code exchange and token refresh. What is added here: keeping the
//! sign-in in the credential store, the loopback listener that receives the
//! browser redirect, and opening the browser.

use std::{net::Ipv4Addr, sync::Arc, time::Duration};

use rmcp::transport::auth::{
    AuthError, AuthorizationCallback, AuthorizationManager, AuthorizationRequest,
    AuthorizationSession, CredentialStore, OAuthClientConfig, StoredCredentials,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use super::vault::{Vault, oauth_key};

/// An OAuth client he registered himself, for servers whose authorization server has no
/// dynamic registration (Google). The secret comes from the credential store and is never
/// printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Client {
    pub id: String,
    pub secret: Option<String>,
    /// Scopes to ask for; empty lets the server's metadata decide.
    pub scopes: Vec<String>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("id", &self.id)
            .field("secret", &self.secret.as_ref().map(|_| "[set]"))
            .field("scopes", &self.scopes)
            .finish()
    }
}

/// Puts his own client (with its secret, which token refresh needs) back on a manager that was
/// restored from the stored sign-in.
pub fn reuse_client(manager: &mut AuthorizationManager, client: &Client) -> Result<(), AuthError> {
    let mut config = OAuthClientConfig::new(client.id.clone(), "http://127.0.0.1/callback")
        .with_scopes(client.scopes.clone());
    if let Some(secret) = &client.secret {
        config = config.with_client_secret(secret.clone());
    }
    manager.configure_client(config)
}

/// Opens a web address in the user's browser.
pub trait BrowserOpener: Send + Sync {
    fn open(&self, url: &str) -> Result<(), String>;
}

/// Keeps one server's sign-in as one value in the vault.
pub struct VaultCredentialStore {
    vault: Arc<dyn Vault>,
    key: String,
}

impl VaultCredentialStore {
    pub fn new(vault: Arc<dyn Vault>, server: &str) -> Self {
        Self { vault, key: oauth_key(server) }
    }
}

fn store_error(message: String) -> AuthError {
    AuthError::CredentialStoreError(message)
}

#[async_trait::async_trait]
impl CredentialStore for VaultCredentialStore {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let Some(text) = self.vault.get(&self.key).map_err(store_error)? else { return Ok(None) };
        // A value that no longer parses counts as signed out.
        Ok(serde_json::from_str(&text).ok())
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let text = serde_json::to_string(&credentials).map_err(|e| store_error(e.to_string()))?;
        self.vault.set(&self.key, &text).map_err(store_error)
    }

    async fn clear(&self) -> Result<(), AuthError> {
        self.vault.delete(&self.key).map(drop).map_err(store_error)
    }
}

/// Whether tokens are stored for this server.
pub fn is_signed_in(vault: &dyn Vault, server: &str) -> bool {
    vault
        .get(&oauth_key(server))
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str::<StoredCredentials>(&text).ok())
        .is_some_and(|stored| stored.token_response.is_some())
}

/// Removes the stored sign-in. Returns whether there was one.
pub fn sign_out(vault: &dyn Vault, server: &str) -> Result<bool, String> {
    vault.delete(&oauth_key(server))
}

/// A manager that uses the stored sign-in of `server`.
pub async fn manager_for(
    url: &str,
    vault: &Arc<dyn Vault>,
    server: &str,
) -> Result<AuthorizationManager, AuthError> {
    let mut manager = AuthorizationManager::new(url).await?;
    manager.set_credential_store(VaultCredentialStore::new(vault.clone(), server));
    Ok(manager)
}

/// What the redirect to the loopback address carried.
#[derive(Debug, PartialEq, Eq)]
pub enum Redirect {
    Code {
        code: String,
        state: String,
        issuer: Option<String>,
    },
    /// The authorization server refused (the user pressed "deny", for instance).
    Denied(String),
    /// Not the redirect (a favicon request, for instance).
    Other,
}

/// Reads the request target of a redirect (`/callback?code=...&state=...`).
pub fn parse_redirect(port: u16, target: &str) -> Redirect {
    let Some(rest) = target.strip_prefix("/callback") else { return Redirect::Other };
    if !(rest.is_empty() || rest.starts_with('?')) {
        return Redirect::Other;
    }
    let full = format!("http://127.0.0.1:{port}{target}");
    let Ok(url) = reqwest::Url::parse(&full) else { return Redirect::Other };
    if let Some((_, error)) = url.query_pairs().find(|(key, _)| key == "error") {
        let detail = url
            .query_pairs()
            .find(|(key, _)| key == "error_description")
            .map(|(_, value)| format!(": {value}"))
            .unwrap_or_default();
        return Redirect::Denied(format!("{error}{detail}"));
    }
    match AuthorizationCallback::from_redirect_url(&full) {
        Ok(callback) => Redirect::Code {
            code: callback.code,
            state: callback.csrf_token,
            issuer: callback.issuer,
        },
        Err(_) => Redirect::Other,
    }
}

const PAGE_OK: &str = "<!doctype html><meta charset=\"utf-8\"><title>Kairos</title><body style=\"font-family:sans-serif;margin:3em\"><h2>로그인이 끝났어요</h2><p>이 창을 닫고 Kairos로 돌아가 주세요.</p>";
const PAGE_FAILED: &str = "<!doctype html><meta charset=\"utf-8\"><title>Kairos</title><body style=\"font-family:sans-serif;margin:3em\"><h2>로그인하지 못했어요</h2><p>이 창을 닫고 Kairos에서 다시 해 주세요.</p>";

async fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let message = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(message.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Request target of the first line, read from at most 8 KB.
async fn read_target(stream: &mut TcpStream) -> Option<String> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    while buffer.len() < 8192 && !buffer.windows(2).any(|w| w == b"\r\n") {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8_lossy(&buffer);
    let line = text.lines().next()?;
    let mut parts = line.split(' ');
    (parts.next()? == "GET").then(|| parts.next().map(str::to_owned))?
}

/// Waits for the redirect on `listener`. Other requests get a 404. The
/// connection of the redirect stays open so the page can say how it ended.
async fn wait_for_redirect(listener: &TcpListener, port: u16) -> (Redirect, TcpStream) {
    loop {
        let Ok((mut stream, _)) = listener.accept().await else { continue };
        let Some(target) = read_target(&mut stream).await else {
            respond(&mut stream, "400 Bad Request", "").await;
            continue;
        };
        match parse_redirect(port, &target) {
            Redirect::Other => respond(&mut stream, "404 Not Found", "").await,
            redirect => return (redirect, stream),
        }
    }
}

/// Why a sign-in did not complete.
#[derive(Debug, PartialEq, Eq)]
pub enum LoginError {
    /// The user refused, or the server did.
    Denied(String),
    TimedOut,
    Cancelled,
    /// Anything else, with the reason.
    Failed(String),
}

impl std::fmt::Display for LoginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied(why) => write!(f, "sign-in was refused: {why}"),
            Self::TimedOut => f.write_str("sign-in was not finished in time"),
            Self::Cancelled => f.write_str("sign-in was cancelled"),
            Self::Failed(why) => write!(f, "sign-in failed: {why}"),
        }
    }
}

fn failed(error: impl std::fmt::Display) -> LoginError {
    LoginError::Failed(error.to_string())
}

/// Signs in to the server at `url`: discovers the authorization server,
/// registers (or uses his own `client`), opens the browser and waits for the redirect on a
/// loopback port, then exchanges the code. The tokens end up in `vault`.
/// `on_url` is told the authorization address before the browser opens, so it
/// can be shown when the browser does not open.
pub async fn login(
    url: &str,
    server: &str,
    vault: &Arc<dyn Vault>,
    opener: &dyn BrowserOpener,
    timeout: Duration,
    on_url: &(dyn Fn(&str) + Send + Sync),
    client: Option<&Client>,
) -> Result<(), LoginError> {
    let mut manager = manager_for(url, vault, server).await.map_err(failed)?;
    let resolution = manager.resolve_metadata().await.map_err(failed)?;
    manager.set_metadata(resolution.metadata);

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.map_err(failed)?;
    let port = listener.local_addr().map_err(failed)?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let mut request = AuthorizationRequest::new(redirect_uri).with_client_name("Kairos");
    if let Some(client) = client {
        request = request.with_preregistered_client(client.id.clone());
        if let Some(secret) = &client.secret {
            request = request.with_client_secret(secret.clone());
        }
        if !client.scopes.is_empty() {
            request = request.with_scopes(client.scopes.iter().cloned());
        }
    }
    let session =
        AuthorizationSession::new(manager, request).await.map_err(|(_, error)| failed(error))?;

    let auth_url = session.get_authorization_url().to_owned();
    on_url(&auth_url);
    if let Err(error) = opener.open(&auth_url) {
        tracing::warn!(%error, "cannot open the browser for the sign-in");
    }

    let waited = tokio::time::timeout(timeout, wait_for_redirect(&listener, port)).await;
    let (redirect, mut stream) = waited.map_err(|_| LoginError::TimedOut)?;
    let result = match redirect {
        Redirect::Code { code, state, issuer } => session
            .handle_callback_with_issuer(&code, &state, issuer.as_deref())
            .await
            .map(drop)
            .map_err(failed),
        Redirect::Denied(why) => Err(LoginError::Denied(why)),
        Redirect::Other => Err(LoginError::Failed("unexpected redirect".to_owned())),
    };
    match &result {
        Ok(()) => respond(&mut stream, "200 OK", PAGE_OK).await,
        Err(_) => respond(&mut stream, "400 Bad Request", PAGE_FAILED).await,
    }
    result
}
