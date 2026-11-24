//! Access from a phone (or another computer) on the same network, or through the user's own
//! VPN or tunnel. Off by default: then nothing listens beyond the loopback listener.
//!
//! When on, a second listener serves the same API under a smaller set of rules:
//! `tls` makes it HTTPS, `devices` holds the paired phones, `gate` authenticates every request
//! and `access` says what a paired device may do. Pairing can only be started on the PC.

mod access;
mod api;
mod devices;
mod gate;
mod limits;
mod tls;

use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

pub(crate) use access::{RemoteCaller, pc_only_response, require_capability};
#[cfg(test)]
pub(crate) use api::{AddressChoice, DevicePatch, PairingBody, RemoteSettingsBody};
pub use api::{RemoteView, SessionView};
pub(crate) use api::{
    clear_pairing, device_delete, device_patch, devices_delete_all, rotate, settings_put, sign_out,
    start_pairing, view_get,
};
pub use devices::{AuditEntry, DeviceView, PairingView};
use kairos_core::{
    config::{RemoteConfig, RemoteTls},
    security,
};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};

use crate::AppState;
use devices::{Audit, Devices, Pairings};
use limits::{Lockout, RateLimiter};

/// What the running listener answers to; the gate reads it on every request.
pub(crate) struct Listening {
    pub(crate) https: bool,
    /// HSTS is only sent for a certificate the user supplied: a self-signed certificate must
    /// stay possible to accept again after a rotation.
    pub(crate) hsts: bool,
    /// Lower-case host names accepted besides IP addresses.
    pub(crate) hosts: Vec<String>,
}

struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    tls: Option<tls::TlsHandle>,
}

/// What the PC shows about the listener.
#[derive(Debug, Clone, Default)]
pub(crate) struct Status {
    pub(crate) listening: Option<SocketAddr>,
    pub(crate) error: Option<String>,
    pub(crate) tls: RemoteTls,
    pub(crate) fingerprint: Option<String>,
}

/// Everything about remote access that lives in this process.
pub struct Remote {
    dir: PathBuf,
    /// The data folder, where the security log is.
    root: PathBuf,
    pub(crate) devices: Devices,
    pub(crate) pairings: Pairings,
    pub(crate) audit: Audit,
    /// Every request, per address.
    pub(crate) address_limit: RateLimiter,
    /// Requests of one paired device.
    pub(crate) device_limit: RateLimiter,
    /// Requests with a missing or wrong device token, per address.
    pub(crate) auth_lockout: Lockout,
    /// Wrong pairing codes, per address.
    pub(crate) pair_lockout: Lockout,
    running: tokio::sync::Mutex<Option<Running>>,
    status: Mutex<Status>,
}

impl Remote {
    pub(crate) fn new(root: &std::path::Path) -> Self {
        let dir = root.join("remote");
        Self {
            devices: Devices::open(&dir),
            pairings: Pairings::default(),
            audit: Audit::open(&dir),
            address_limit: RateLimiter::new(120, 30.0),
            device_limit: RateLimiter::new(120, 20.0),
            auth_lockout: Lockout::new(20, Duration::from_secs(300), Duration::from_secs(600)),
            pair_lockout: Lockout::new(5, Duration::from_secs(600), Duration::from_secs(900)),
            dir,
            root: root.to_path_buf(),
            running: tokio::sync::Mutex::new(None),
            status: Mutex::default(),
        }
    }

    pub(crate) fn status(&self) -> Status {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set_status(&self, status: Status) {
        *self.status.lock().unwrap_or_else(PoisonError::into_inner) = status;
    }

    /// The address the remote listener is bound to, while it runs.
    pub fn listening(&self) -> Option<SocketAddr> {
        self.status().listening
    }

    /// The certificate fingerprint the pairing screen shows, while the listener uses TLS.
    pub fn fingerprint(&self) -> Option<String> {
        self.status().fingerprint
    }

    /// Writes what a device did to the audit log and to the security log.
    pub(crate) fn record(&self, caller: &RemoteCaller, action: &str, detail: &str) {
        self.audit.record(&caller.id, &caller.name, action, detail, &caller.addr);
        let task = detail
            .strip_prefix("tasks/")
            .and_then(|rest| rest.split('/').next())
            .map(str::to_owned);
        self.security_log(&format!("{}: {}", caller.name, action_label(action)), task);
    }

    /// An event of the remote access itself (a PC action, or a lockout).
    pub(crate) fn security_log(&self, text: &str, task: Option<String>) {
        security::record(
            &self.root,
            &security::LogEntry {
                time: chrono::Local::now().to_rfc3339(),
                event: "remote".to_owned(),
                kind: "remote".to_owned(),
                files: vec![text.to_owned()],
                task,
                id: None,
            },
        );
    }

    /// Stops the listener (if any) and closes every open stream.
    pub async fn stop(&self) {
        let running = self.running.lock().await.take();
        if let Some(running) = running {
            let _ = running.stop.send(true);
            let mut task = running.task;
            if tokio::time::timeout(Duration::from_secs(3), &mut task).await.is_err() {
                task.abort();
            }
        }
        let status = self.status();
        self.set_status(Status { listening: None, fingerprint: None, ..status });
    }
}

/// Starts, restarts or stops the listener to match `config`. A problem (a busy port, a bad
/// certificate) is kept in the status for the settings screen rather than failing the server.
pub(crate) async fn apply(state: &AppState, config: &RemoteConfig) {
    let remote = state.remote();
    remote.stop().await;
    if !config.enabled {
        remote.set_status(Status { tls: config.tls, ..Status::default() });
        return;
    }
    let mut status = Status { tls: config.tls, ..Status::default() };
    match start(state, config).await {
        Ok((running, addr, fingerprint)) => {
            status.listening = Some(addr);
            status.fingerprint = fingerprint;
            *remote.running.lock().await = Some(running);
            tracing::info!(%addr, tls = config.tls.as_str(), "remote access is on");
        }
        Err(message) => {
            tracing::warn!(error = %message, "remote access could not start");
            status.error = Some(message);
        }
    }
    remote.set_status(status);
}

async fn load_identity(
    state: &AppState,
    config: &RemoteConfig,
) -> Result<Option<tls::Identity>, String> {
    let dir = state.remote().dir.clone();
    let config = config.clone();
    let names = certificate_names(&config);
    let loaded = tokio::task::spawn_blocking(move || match config.tls {
        RemoteTls::Off => Ok(None),
        RemoteTls::SelfSigned => tls::self_signed(&dir, &names).map(Some),
        RemoteTls::Files => tls::from_files(
            std::path::Path::new(config.cert_file.trim()),
            std::path::Path::new(config.key_file.trim()),
        )
        .map(Some),
    })
    .await;
    loaded.map_err(|_| "인증서를 준비하지 못했습니다.".to_owned())?
}

fn certificate_names(config: &RemoteConfig) -> Vec<String> {
    let mut names = tls::certificate_names(
        config.bind,
        computer_name().as_deref(),
        &local_addresses(config.bind),
    );
    names.extend(config.hosts.iter().cloned());
    names
}

async fn start(
    state: &AppState,
    config: &RemoteConfig,
) -> Result<(Running, SocketAddr, Option<String>), String> {
    let identity = load_identity(state, config).await?;
    let listener = TcpListener::bind(config.bind).await.map_err(|error| {
        format!(
            "{} 주소를 쓸 수 없습니다 ({error}). 다른 프로그램이 같은 포트를 쓰고 있거나, 이 PC에 없는 주소일 수 있습니다.",
            config.bind
        )
    })?;
    let addr = listener.local_addr().map_err(|error| error.to_string())?;
    let (stop, stopped) = watch::channel(false);
    let listening = Arc::new(Listening {
        https: identity.is_some(),
        hsts: config.tls == RemoteTls::Files,
        hosts: config.hosts.iter().map(|host| host.to_ascii_lowercase()).collect(),
    });
    let router = gate::router(state.clone(), listening, stopped.clone());
    let service = router.into_make_service_with_connect_info::<gate::Peer>();
    let mut shutdown = stopped;
    let graceful = async move {
        let _ = shutdown.wait_for(|stop| *stop).await;
    };
    let fingerprint = identity.as_ref().map(|identity| identity.fingerprint.clone());
    let (task, handle) = match identity {
        Some(identity) => {
            let config = identity.server_config()?;
            let handle = tls::TlsHandle::new(config);
            let tls_listener = tls::TlsListener::new(listener, handle.clone())
                .map_err(|error| error.to_string())?;
            let task = tokio::spawn(async move {
                let _ = axum::serve(tls_listener, service).with_graceful_shutdown(graceful).await;
            });
            (task, Some(handle))
        }
        None => {
            let task = tokio::spawn(async move {
                let _ = axum::serve(listener, service).with_graceful_shutdown(graceful).await;
            });
            (task, None)
        }
    };
    kairos_core::policy::register_listen_addr(addr);
    Ok((Running { stop, task, tls: handle }, addr, fingerprint))
}

/// A new self-signed certificate; the listener uses it for the next connection. Returns the
/// new fingerprint.
pub(crate) async fn rotate_certificate(
    state: &AppState,
    config: &RemoteConfig,
) -> Result<String, String> {
    if config.tls != RemoteTls::SelfSigned {
        return Err("직접 만든 인증서를 쓰는 경우에만 새로 만들 수 있습니다.".to_owned());
    }
    let remote = state.remote();
    let dir = remote.dir.clone();
    let names = certificate_names(config);
    let identity = tokio::task::spawn_blocking(move || tls::rotate(&dir, &names))
        .await
        .map_err(|_| "인증서를 만들지 못했습니다.".to_owned())??;
    let fingerprint = identity.fingerprint.clone();
    if let Some(running) = remote.running.lock().await.as_ref()
        && let Some(handle) = &running.tls
    {
        handle.replace(identity.server_config()?);
        let mut status = remote.status();
        status.fingerprint = Some(fingerprint.clone());
        remote.set_status(status);
    }
    Ok(fingerprint)
}

/// This computer's name, when the environment tells it.
pub(crate) fn computer_name() -> Option<String> {
    ["COMPUTERNAME", "HOSTNAME"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .map(|name| name.trim().to_owned())
        .find(|name| kairos_core::config::valid_host_name(name))
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|name| name.trim().to_owned())
                .filter(|name| kairos_core::config::valid_host_name(name))
        })
}

/// Addresses of this PC on the networks it is connected to. Without a network library, each
/// probe asks the OS which local address it would use to reach a private or public address;
/// nothing is sent. A specific bind address is the only candidate.
pub(crate) fn local_addresses(bind: SocketAddr) -> Vec<IpAddr> {
    if !bind.ip().is_unspecified() {
        return vec![bind.ip()];
    }
    let mut found = Vec::new();
    for target in [
        "192.168.1.1:9",
        "192.168.0.1:9",
        "10.0.0.1:9",
        "172.16.0.1:9",
        "100.100.100.100:9",
        "8.8.8.8:9",
    ] {
        let probe = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|socket| {
            socket.connect(target)?;
            socket.local_addr()
        });
        if let Ok(local) = probe
            && !local.ip().is_loopback()
            && !local.ip().is_unspecified()
            && !found.contains(&local.ip())
        {
            found.push(local.ip());
        }
    }
    found
}

/// The audit action as the security log shows it.
pub(crate) fn action_label(action: &str) -> &'static str {
    match action {
        "pair" => "기기 등록",
        "task_start" => "업무 시작",
        "message" => "메시지 전송",
        "cancel_message" => "대기 메시지 취소",
        "stop" => "업무 중단",
        "resume" => "업무 이어하기",
        "approve" => "승인 허용",
        "deny" => "승인 거부",
        "answer" => "질문에 답함",
        "upload" => "파일 올림",
        "backlog_dismiss" => "할 일 정리",
        "backlog_answer" => "할 일 질문에 답함",
        "sign_out" => "로그아웃",
        _ => "작업",
    }
}

/// One row of the route table: whether a paired device may use a route of the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteAccess {
    pub method: &'static str,
    /// The route as the router names it, e.g. `/api/tasks/{id}/stop`.
    pub path: &'static str,
    /// Paired devices may use it (the PC always may).
    pub remote: bool,
}

/// Every route of the API with what a paired device may do. A route missing here is refused
/// to paired devices.
pub fn route_table() -> Vec<RouteAccess> {
    access::RULES
        .iter()
        .map(|rule| RouteAccess {
            method: rule.method,
            path: rule.path,
            remote: rule.reach == access::Reach::Remote,
        })
        .collect()
}
