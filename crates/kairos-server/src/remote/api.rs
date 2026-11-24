//! The PC's endpoints for managing remote access (all PC-only), and the one endpoint a
//! paired device can use on itself.

use std::{collections::BTreeMap, time::Instant};

use axum::{
    Extension, Json,
    extract::{Path as UrlPath, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use kairos_core::{
    config::{RemoteTls, valid_host_name},
    config_edit,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    RemoteCaller, apply, computer_name,
    devices::{AuditEntry, DeviceView, PairingView},
    local_addresses, rotate_certificate,
};
use crate::{AppState, config_api, error};

/// Whether this browser is a paired device.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct SessionView {
    pub paired: bool,
    #[cfg_attr(test, ts(optional = nullable))]
    pub name: Option<String>,
    /// Sent back in `X-Kairos-CSRF` with every request that changes something.
    #[cfg_attr(test, ts(optional = nullable))]
    pub csrf: Option<String>,
}

/// A way the phone can reach this PC.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct AddressChoice {
    pub host: String,
    /// `ip`, `name` or `custom`.
    pub kind: String,
    /// The address without a path, e.g. `https://192.168.0.5:7879`.
    pub base: String,
}

/// Everything the 원격 접속 settings screen shows.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct RemoteView {
    pub enabled: bool,
    pub bind: String,
    /// `self_signed`, `files` or `off`.
    #[cfg_attr(test, ts(type = "\"self_signed\" | \"files\" | \"off\""))]
    pub tls: &'static str,
    pub cert_file: String,
    pub key_file: String,
    pub hosts: Vec<String>,
    /// The address in use, while the listener runs.
    #[cfg_attr(test, ts(optional = nullable))]
    pub listening: Option<String>,
    /// Why the listener could not start, in Korean.
    #[cfg_attr(test, ts(optional = nullable))]
    pub error: Option<String>,
    /// SHA-256 of the certificate, `AB:CD:...`, while the listener uses TLS.
    #[cfg_attr(test, ts(optional = nullable))]
    pub fingerprint: Option<String>,
    pub addresses: Vec<AddressChoice>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub computer: Option<String>,
    pub devices: Vec<DeviceView>,
    pub audit: Vec<AuditEntry>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub pairing: Option<PairingView>,
    /// The config file can be written (settings can change).
    pub can_edit: bool,
}

fn host_in_url(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_owned() }
}

fn addresses(state: &AppState) -> Vec<AddressChoice> {
    let Some(config) = state.tasks().config_state() else { return Vec::new() };
    let remote = &config.saved.remote;
    let port = state.remote().listening().map_or(remote.bind.port(), |addr| addr.port());
    let scheme = if remote.tls == RemoteTls::Off { "http" } else { "https" };
    let choice = |host: String, kind: &str| AddressChoice {
        base: format!("{scheme}://{}:{port}", host_in_url(&host)),
        host,
        kind: kind.to_owned(),
    };
    let mut list: Vec<AddressChoice> =
        local_addresses(remote.bind).into_iter().map(|ip| choice(ip.to_string(), "ip")).collect();
    if let Some(name) = computer_name() {
        list.push(choice(name, "name"));
    }
    list.extend(remote.hosts.iter().cloned().map(|host| choice(host, "name")));
    list
}

fn build_view(state: &AppState) -> RemoteView {
    let config = state.tasks().config_state();
    let saved = config.as_ref().map(|config| config.saved.remote.clone()).unwrap_or_default();
    let status = state.remote().status();
    RemoteView {
        enabled: saved.enabled,
        bind: saved.bind.to_string(),
        tls: saved.tls.as_str(),
        cert_file: saved.cert_file,
        key_file: saved.key_file,
        hosts: saved.hosts,
        listening: status.listening.map(|addr| addr.to_string()),
        error: status.error,
        fingerprint: status.fingerprint,
        addresses: addresses(state),
        computer: computer_name(),
        devices: state.remote().devices.list(),
        audit: state.remote().audit.recent(50),
        pairing: state.remote().pairings.view(Instant::now()),
        can_edit: config.is_some(),
    }
}

pub(crate) async fn view_get(State(state): State<AppState>) -> Json<RemoteView> {
    Json(build_view(&state))
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct RemoteSettingsBody {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub enabled: Option<bool>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub bind: Option<String>,
    /// `self_signed`, `files` or `off`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub tls: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub cert_file: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub key_file: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub hosts: Option<Vec<String>>,
}

fn invalid(fields: BTreeMap<String, String>) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": "설정 값을 확인하세요.", "fields": fields })))
        .into_response()
}

fn settings_edits(
    body: &RemoteSettingsBody,
) -> Result<Vec<(&'static str, Value)>, BTreeMap<String, String>> {
    let mut edits = Vec::new();
    let mut problems = BTreeMap::new();
    if let Some(enabled) = body.enabled {
        edits.push(("remote.enabled", json!(enabled)));
    }
    if let Some(bind) = &body.bind {
        match bind.trim().parse::<std::net::SocketAddr>() {
            Ok(addr) => edits.push(("remote.bind", json!(addr.to_string()))),
            Err(_) => {
                problems.insert(
                    "remote.bind".to_owned(),
                    "주소:포트 형식으로 적으세요 (예: 0.0.0.0:7879).".to_owned(),
                );
            }
        }
    }
    if let Some(tls) = &body.tls {
        if ["self_signed", "files", "off"].contains(&tls.as_str()) {
            edits.push(("remote.tls", json!(tls)));
        } else {
            problems.insert("remote.tls".to_owned(), "목록에 있는 값을 고르세요.".to_owned());
        }
    }
    for (key, value) in [("remote.cert_file", &body.cert_file), ("remote.key_file", &body.key_file)]
    {
        if let Some(path) = value {
            let path = path.trim();
            if path.chars().count() > 500 || path.contains('\0') {
                problems.insert(key.to_owned(), "경로가 올바르지 않습니다.".to_owned());
            } else {
                edits.push((key, json!(path)));
            }
        }
    }
    if let Some(hosts) = &body.hosts {
        let cleaned: Vec<String> = hosts
            .iter()
            .map(|host| host.trim().to_ascii_lowercase())
            .filter(|host| !host.is_empty())
            .collect();
        if cleaned.len() > 20 || !cleaned.iter().all(|host| valid_host_name(host)) {
            problems.insert(
                "remote.hosts".to_owned(),
                "호스트 이름에는 영문, 숫자, - . 만 쓸 수 있습니다.".to_owned(),
            );
        } else {
            edits.push(("remote.hosts", json!(cleaned)));
        }
    }
    if problems.is_empty() { Ok(edits) } else { Err(problems) }
}

pub(crate) async fn settings_put(
    State(state): State<AppState>,
    Json(body): Json<RemoteSettingsBody>,
) -> Response {
    let edits = match settings_edits(&body) {
        Ok(edits) => edits,
        Err(problems) => return invalid(problems),
    };
    let saving = state.clone();
    let saved = tokio::task::spawn_blocking(move || {
        saving.tasks().update_config(|current| {
            let borrowed: Vec<config_edit::Edit<'_>> =
                edits.iter().map(|(key, value)| (*key, Some(value))).collect();
            config_api::rewrite(current, |existing| config_edit::apply(existing, &borrowed))
        })
    })
    .await;
    let config = match saved {
        Ok(Some(Ok(config))) => config,
        Ok(Some(Err(config_api::ChangeError::Invalid { fields, .. }))) => return invalid(fields),
        Ok(Some(Err(config_api::ChangeError::File(message)))) => {
            return error(StatusCode::INTERNAL_SERVER_ERROR, &message);
        }
        Ok(None) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "이 실행 방식에서는 설정을 바꿀 수 없습니다.",
            );
        }
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "설정을 저장하지 못했습니다."),
    };
    let remote = state.remote();
    match body.enabled {
        Some(true) => remote.security_log("PC에서 원격 접속을 켬", None),
        Some(false) => remote.security_log("PC에서 원격 접속을 끔", None),
        None => remote.security_log("PC에서 원격 접속 설정을 바꿈", None),
    }
    apply(&state, &config.saved.remote).await;
    Json(build_view(&state)).into_response()
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Default, Deserialize)]
pub struct PairingBody {
    /// The host the phone should open (an address or a name); the first found address when absent.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub host: Option<String>,
}

fn qr_svg(text: &str) -> String {
    use qrcode::{QrCode, render::svg};
    QrCode::new(text.as_bytes())
        .map(|code| {
            code.render::<svg::Color<'_>>()
                .min_dimensions(224, 224)
                .quiet_zone(true)
                .dark_color(svg::Color("#000000"))
                .light_color(svg::Color("#ffffff"))
                .build()
        })
        .unwrap_or_default()
}

pub(crate) async fn start_pairing(
    State(state): State<AppState>,
    body: Option<Json<PairingBody>>,
) -> Response {
    let remote = state.remote();
    let Some(listening) = remote.listening() else {
        return error(StatusCode::CONFLICT, "원격 접속이 꺼져 있거나 시작되지 않았습니다.");
    };
    let https = remote.status().tls != RemoteTls::Off;
    let requested = body.and_then(|Json(body)| body.host).map(|host| host.trim().to_owned());
    let host = match requested.filter(|host| !host.is_empty()) {
        Some(host) => host,
        None => match addresses(&state).into_iter().next() {
            Some(choice) => choice.host,
            None => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "이 PC의 주소를 찾지 못했습니다. 휴대폰이 접속할 주소를 직접 입력하세요.",
                );
            }
        },
    };
    if host.parse::<std::net::IpAddr>().is_err() && !valid_host_name(&host) {
        return error(StatusCode::BAD_REQUEST, "주소가 올바르지 않습니다.");
    }
    let scheme = if https { "https" } else { "http" };
    let base = format!("{scheme}://{}:{}", host_in_url(&host), listening.port());
    let made = remote.pairings.start(|digits| {
        let url = format!("{base}/#pair={digits}");
        let svg = qr_svg(&url);
        (url, svg)
    });
    if let Err(failure) = made {
        tracing::warn!(error = %failure, "cannot make a pairing code");
        return error(StatusCode::INTERNAL_SERVER_ERROR, "등록 코드를 만들지 못했습니다.");
    }
    remote.security_log("PC에서 기기 등록 코드를 만듦", None);
    Json(remote.pairings.view(Instant::now())).into_response()
}

pub(crate) async fn clear_pairing(State(state): State<AppState>) -> Response {
    state.remote().pairings.cancel();
    StatusCode::NO_CONTENT.into_response()
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct DevicePatch {
    pub name: String,
}

pub(crate) async fn device_patch(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<DevicePatch>,
) -> Response {
    match state.remote().devices.rename(&id, &body.name) {
        Some(device) => Json(device).into_response(),
        None => error(StatusCode::NOT_FOUND, "해당 기기가 없거나 이름이 비어 있습니다."),
    }
}

pub(crate) async fn device_delete(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    let remote = state.remote();
    match remote.devices.revoke(&id) {
        Some(name) => {
            remote.security_log(&format!("PC에서 기기 해제: {name}"), None);
            StatusCode::NO_CONTENT.into_response()
        }
        None => error(StatusCode::NOT_FOUND, "해당 기기가 없습니다."),
    }
}

pub(crate) async fn devices_delete_all(State(state): State<AppState>) -> Response {
    let remote = state.remote();
    let count = remote.devices.revoke_all();
    remote.security_log(&format!("PC에서 모든 기기 해제 ({count}대)"), None);
    StatusCode::NO_CONTENT.into_response()
}

pub(crate) async fn rotate(State(state): State<AppState>) -> Response {
    let Some(config) = state.tasks().config_state() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "이 실행 방식에서는 쓸 수 없습니다.");
    };
    match rotate_certificate(&state, &config.saved.remote).await {
        Ok(_) => {
            state.remote().security_log("PC에서 인증서를 새로 만듦", None);
            Json(build_view(&state)).into_response()
        }
        Err(message) => error(StatusCode::BAD_REQUEST, &message),
    }
}

/// A paired device signs itself out: its token stops working and its cookie is cleared.
pub(crate) async fn sign_out(
    State(state): State<AppState>,
    caller: Option<Extension<RemoteCaller>>,
) -> Response {
    let Some(Extension(caller)) = caller else {
        return error(StatusCode::BAD_REQUEST, "등록된 기기에서만 쓸 수 있습니다.");
    };
    state.remote().devices.revoke(&caller.id);
    let mut response = StatusCode::NO_CONTENT.into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("kairos_device=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict"),
    );
    response
}
