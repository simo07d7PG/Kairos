//! The remote listener's front door: checks the `Host` and `Origin` headers, limits request
//! rates, authenticates the device cookie, enforces the CSRF header, and adds the security
//! headers. Pairing (`POST /api/pair`) and the session check (`GET /api/session`) are the
//! only API routes that work without a device.

use std::{net::SocketAddr, sync::Arc, time::Instant};

use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Request, State, connect_info::Connected},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    serve::IncomingStream,
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;

use super::{
    Listening, RemoteCaller,
    api::SessionView,
    devices::{Authenticated, PairError, default_name},
    tls,
};
use crate::{AppState, constant_time_eq, error};

/// The cookie that carries `<device id>.<secret>`.
pub(crate) const COOKIE: &str = "kairos_device";
/// The header that carries the CSRF value on requests that change something.
pub(crate) const CSRF_HEADER: &str = "x-kairos-csrf";
/// About 400 days, the longest a browser keeps a cookie.
const COOKIE_MAX_AGE: u64 = 34_560_000;

/// Who is connected, as the listeners report it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Peer(pub(crate) SocketAddr);

impl Connected<IncomingStream<'_, tls::TlsListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, tls::TlsListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

impl Connected<IncomingStream<'_, tokio::net::TcpListener>> for Peer {
    fn connect_info(stream: IncomingStream<'_, tokio::net::TcpListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

#[derive(Clone)]
struct Gate {
    state: AppState,
    listening: Arc<Listening>,
    stopped: watch::Receiver<bool>,
}

/// The API for paired devices: the PC's API behind the gate, plus the two public routes.
pub(crate) fn router(
    state: AppState,
    listening: Arc<Listening>,
    stopped: watch::Receiver<bool>,
) -> Router {
    let gate = Gate { state: state.clone(), listening, stopped };
    let public = Router::new()
        .route("/api/pair", post(pair))
        .route("/api/session", get(session))
        .with_state(gate.clone());
    crate::router(state).merge(public).layer(middleware::from_fn_with_state(gate, remote_gate))
}

fn too_many(wait: std::time::Duration, message: &str) -> Response {
    let mut response = error(StatusCode::TOO_MANY_REQUESTS, message);
    let seconds = wait.as_secs().max(1);
    if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

fn text(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// The host part of a `Host` value, lower case, without a port.
fn host_name(value: &str) -> String {
    let value = value.trim().to_ascii_lowercase();
    if let Some(rest) = value.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("").to_owned();
    }
    match value.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) => {
            host.to_owned()
        }
        _ => value,
    }
}

/// The host (and port) the request was addressed to: the `Host` header, or the authority an
/// HTTP/2 request carries instead.
fn request_host(request: &Request) -> Option<String> {
    text(request.headers(), header::HOST)
        .map(str::to_owned)
        .or_else(|| request.uri().authority().map(|authority| authority.to_string()))
}

impl Gate {
    /// Only addresses, `localhost`, this computer's name and the configured names are served:
    /// a page on another site cannot reach the listener through a name it controls.
    fn host_allowed(&self, request: &Request) -> bool {
        let Some(value) = request_host(request) else { return false };
        let name = host_name(&value);
        if name.parse::<std::net::IpAddr>().is_ok() || name == "localhost" {
            return true;
        }
        if self.listening.hosts.contains(&name) {
            return true;
        }
        super::computer_name().is_some_and(|computer| {
            let computer = computer.to_ascii_lowercase();
            name == computer || name == format!("{computer}.local")
        })
    }

    /// A request that changes something must come from this listener's own pages.
    fn origin_allowed(&self, request: &Request) -> bool {
        let Some(origin) = text(request.headers(), header::ORIGIN) else { return true };
        let scheme = if self.listening.https { "https://" } else { "http://" };
        let Some(rest) = origin.strip_prefix(scheme) else { return false };
        let host = request_host(request).unwrap_or_default();
        rest.eq_ignore_ascii_case(&host)
    }

    fn secure_cookie(&self) -> bool {
        self.listening.https
    }

    fn finish(&self, mut response: Response, api: bool) -> Response {
        let headers = response.headers_mut();
        headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        if api && !headers.contains_key(header::CACHE_CONTROL) {
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        }
        if self.listening.hsts {
            headers.insert(
                header::STRICT_TRANSPORT_SECURITY,
                HeaderValue::from_static("max-age=31536000"),
            );
        }
        response
    }
}

fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers.get_all(header::COOKIE).iter().filter_map(|value| value.to_str().ok()).find_map(
        |line| {
            line.split(';').find_map(|part| {
                let (name, value) = part.trim().split_once('=')?;
                (name == COOKIE).then(|| value.to_owned())
            })
        },
    )
}

fn is_event_stream(response: &Response) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

/// Ends a stream when its device is revoked or the listener stops.
fn end_stream_when(
    response: Response,
    mut revoked: watch::Receiver<bool>,
    mut stopped: watch::Receiver<bool>,
) -> Response {
    let (parts, body) = response.into_parts();
    let end = async move {
        tokio::select! {
            _ = revoked.wait_for(|gone| *gone) => {}
            _ = stopped.wait_for(|stop| *stop) => {}
        }
    };
    let stream = body.into_data_stream().take_until(end);
    Response::from_parts(parts, Body::from_stream(stream))
}

async fn remote_gate(State(gate): State<Gate>, mut request: Request, next: Next) -> Response {
    let remote = gate.state.remote();
    let now = Instant::now();
    let address = request
        .extensions()
        .get::<ConnectInfo<Peer>>()
        .map(|info| info.0.0.ip().to_string())
        .unwrap_or_default();
    let path = request.uri().path().to_owned();
    let api = path.starts_with("/api/");

    if !gate.host_allowed(&request) {
        let refusal = error(
            StatusCode::MISDIRECTED_REQUEST,
            "이 이름으로는 접속할 수 없습니다. PC의 IP 주소나 PC 이름으로 여세요. VPN이나 터널의 이름은 설정의 허용 호스트에 추가해야 합니다.",
        );
        return gate.finish(refusal, api);
    }
    if let Err(wait) = remote.address_limit.take(&address, now) {
        let refusal = too_many(wait, "요청이 너무 많습니다. 잠시 뒤에 다시 시도하세요.");
        return gate.finish(refusal, api);
    }
    // The page itself and its files carry no secrets.
    if !api {
        return gate.finish(next.run(request).await, false);
    }
    let changes = !matches!(*request.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if changes && !gate.origin_allowed(&request) {
        let refusal = error(StatusCode::FORBIDDEN, "다른 사이트에서 보낸 요청은 받지 않습니다.");
        return gate.finish(refusal, true);
    }
    if path == "/api/pair" || path == "/api/session" {
        return gate.finish(next.run(request).await, true);
    }

    let device =
        cookie_token(request.headers()).and_then(|token| remote.devices.authenticate(&token));
    let Some(device) = device else {
        // Failures lock the address out of further guesses. A paired device is never held
        // back by them: behind a tunnel every client can share one address.
        if let Err(wait) = remote.auth_lockout.check(&address, now) {
            let refusal =
                too_many(wait, "인증 실패가 너무 많아 잠시 막혔습니다. 나중에 다시 시도하세요.");
            return gate.finish(refusal, true);
        }
        if remote.auth_lockout.fail(&address, now) {
            remote.security_log(&format!("{address}: 인증 실패가 반복되어 잠시 막음"), None);
        }
        let refusal = error(
            StatusCode::UNAUTHORIZED,
            "등록되지 않았거나 해제된 기기입니다. PC에서 새 코드를 만들어 다시 등록하세요.",
        );
        return gate.finish(refusal, true);
    };
    if changes {
        let sent =
            text(request.headers(), header::HeaderName::from_static(CSRF_HEADER)).unwrap_or("");
        if !constant_time_eq(sent.as_bytes(), device.csrf.as_bytes()) {
            let refusal = error(
                StatusCode::FORBIDDEN,
                "요청을 확인하지 못했습니다. 페이지를 새로고침하세요.",
            );
            return gate.finish(refusal, true);
        }
    }
    if let Err(wait) = remote.device_limit.take(&device.id, now) {
        let refusal = too_many(wait, "요청이 너무 많습니다. 잠시 뒤에 다시 시도하세요.");
        return gate.finish(refusal, true);
    }
    remote.devices.touch(&device.id, &address);
    let revoked = remote.devices.revoked(&device.id);
    request.extensions_mut().insert(RemoteCaller {
        id: device.id.clone(),
        name: device.name.clone(),
        addr: address,
    });
    let mut response = next.run(request).await;
    if is_event_stream(&response) {
        response = end_stream_when(response, revoked, gate.stopped.clone());
    }
    gate.finish(response, true)
}

#[derive(Deserialize)]
struct PairBody {
    code: String,
    #[serde(default)]
    name: String,
}

/// The phone enters the code from the PC's screen and gets its device cookie.
async fn pair(
    State(gate): State<Gate>,
    ConnectInfo(Peer(peer)): ConnectInfo<Peer>,
    headers: HeaderMap,
    Json(body): Json<PairBody>,
) -> Response {
    let remote = gate.state.remote();
    let now = Instant::now();
    let address = peer.ip().to_string();
    if let Err(wait) = remote.pair_lockout.check(&address, now) {
        return too_many(
            wait,
            "코드를 여러 번 잘못 입력해 잠시 막혔습니다. 나중에 다시 시도하세요.",
        );
    }
    match remote.pairings.redeem(&body.code, now) {
        Ok(()) => {}
        Err(failure) => {
            if remote.pair_lockout.fail(&address, now) {
                remote
                    .security_log(&format!("{address}: 등록 코드를 여러 번 틀려 잠시 막음"), None);
            }
            let message = match failure {
                PairError::NoCode => {
                    "PC에 표시된 등록 코드가 없습니다. PC의 설정 > 원격 접속에서 새 코드를 만드세요."
                }
                PairError::Expired => "코드가 만료되었습니다. PC에서 새 코드를 만드세요.",
                PairError::Wrong => "코드가 맞지 않습니다.",
            };
            return error(StatusCode::BAD_REQUEST, message);
        }
    }
    if remote.devices.count() >= super::devices::MAX_DEVICES {
        return error(
            StatusCode::CONFLICT,
            "등록할 수 있는 기기 수를 넘었습니다. PC에서 쓰지 않는 기기를 해제하세요.",
        );
    }
    remote.pair_lockout.clear(&address);
    let agent = text(&headers, header::USER_AGENT).unwrap_or("");
    let name = if body.name.trim().is_empty() { default_name(agent) } else { body.name.as_str() };
    let device = match remote.devices.add(name, &address) {
        Ok(device) => device,
        Err(failure) => {
            tracing::warn!(error = %failure, "cannot pair a device");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "기기를 등록하지 못했습니다.");
        }
    };
    let caller =
        RemoteCaller { id: device.view.id.clone(), name: device.view.name.clone(), addr: address };
    remote.record(&caller, "pair", "");
    let secure = if gate.secure_cookie() { "; Secure" } else { "" };
    let cookie = format!(
        "{COOKIE}={}; Path=/; Max-Age={COOKIE_MAX_AGE}; HttpOnly; SameSite=Strict{secure}",
        device.token
    );
    let mut response = (
        StatusCode::CREATED,
        Json(SessionView { paired: true, name: Some(device.view.name), csrf: Some(device.csrf) }),
    )
        .into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

/// Whether this browser is paired, and the CSRF value to send with changes.
async fn session(State(gate): State<Gate>, headers: HeaderMap) -> Response {
    let device: Option<Authenticated> =
        cookie_token(&headers).and_then(|token| gate.state.remote().devices.authenticate(&token));
    let view = match device {
        Some(device) => {
            SessionView { paired: true, name: Some(device.name), csrf: Some(device.csrf) }
        }
        None => SessionView { paired: false, name: None, csrf: None },
    };
    Json(json!(view)).into_response()
}
