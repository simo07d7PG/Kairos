//! The certificate of the remote listener and the TLS accept loop.
//!
//! A self-signed certificate is made on first use and kept in the data folder (the key file
//! is private to this user where the OS supports it). The user can instead supply a
//! certificate and key. TLS uses rustls with the `ring` provider.

use std::{
    fs, io,
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::{Arc, PoisonError, RwLock},
    time::{Duration, SystemTime},
};

use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use sha2::{Digest, Sha256};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc},
    task::JoinHandle,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

const CERT_FILE: &str = "cert.pem";
const KEY_FILE: &str = "key.pem";
/// A self-signed certificate this old is replaced when the listener starts.
const MAX_AGE: Duration = Duration::from_secs(700 * 24 * 3600);
/// How long a client may take to finish the handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Handshakes in progress at once; further connections are dropped until some finish.
const MAX_HANDSHAKES: usize = 64;

/// A certificate chain with its key, and the SHA-256 fingerprint of the first certificate.
pub(crate) struct Identity {
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    /// `AB:CD:...`, upper case, as browsers show it.
    pub(crate) fingerprint: String,
}

impl Identity {
    fn new(
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> Result<Self, String> {
        let first = chain.first().ok_or("인증서 파일에 인증서가 없습니다.")?;
        let fingerprint = fingerprint(first.as_ref());
        let identity = Self { chain, key, fingerprint };
        // Building the config checks that the key belongs to the certificate.
        identity.server_config()?;
        Ok(identity)
    }

    pub(crate) fn server_config(&self) -> Result<Arc<ServerConfig>, String> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| format!("TLS를 시작하지 못했습니다: {error}"))?
            .with_no_client_auth()
            .with_single_cert(self.chain.clone(), self.key.clone_key())
            .map_err(|_| {
                "인증서와 개인 키가 서로 맞지 않거나 형식이 올바르지 않습니다.".to_owned()
            })?;
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }
}

/// SHA-256 of a DER certificate, as `AB:CD:...`.
pub(crate) fn fingerprint(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    let hex: Vec<String> = digest.iter().map(|byte| format!("{byte:02X}")).collect();
    hex.join(":")
}

fn parse(cert_pem: &[u8], key_pem: &[u8]) -> Result<Identity, String> {
    let chain = CertificateDer::pem_slice_iter(cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "인증서 파일을 읽을 수 없습니다. PEM 형식인지 확인하세요.".to_owned())?;
    let key = PrivateKeyDer::from_pem_slice(key_pem)
        .map_err(|_| "개인 키 파일을 읽을 수 없습니다. PEM 형식인지 확인하세요.".to_owned())?;
    Identity::new(chain, key)
}

/// A certificate and key the user supplies.
pub(crate) fn from_files(cert: &Path, key: &Path) -> Result<Identity, String> {
    let read = |path: &Path, what: &str| {
        fs::read(path)
            .map_err(|error| format!("{what} 파일을 열 수 없습니다 ({}): {error}", path.display()))
    };
    parse(&read(cert, "인증서")?, &read(key, "개인 키")?)
}

/// The self-signed certificate kept in `dir`, made first if there is none (or it is too old).
pub(crate) fn self_signed(dir: &Path, names: &[String]) -> Result<Identity, String> {
    if let Some(found) = load_kept(dir) {
        return Ok(found);
    }
    create(dir, names)
}

/// Replaces the kept certificate with a new one.
pub(crate) fn rotate(dir: &Path, names: &[String]) -> Result<Identity, String> {
    create(dir, names)
}

fn load_kept(dir: &Path) -> Option<Identity> {
    let cert_path = dir.join(CERT_FILE);
    let age = fs::metadata(&cert_path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| SystemTime::now().duration_since(time).ok())?;
    if age > MAX_AGE {
        return None;
    }
    parse(&fs::read(&cert_path).ok()?, &fs::read(dir.join(KEY_FILE)).ok()?).ok()
}

fn create(dir: &Path, names: &[String]) -> Result<Identity, String> {
    let made = generate(names).map_err(|error| format!("인증서를 만들지 못했습니다: {error}"))?;
    fs::create_dir_all(dir).map_err(|error| format!("인증서 폴더를 만들 수 없습니다: {error}"))?;
    // The key goes first: a certificate without its key is useless, the reverse is merely stale.
    write_private(&dir.join(KEY_FILE), made.key_pem.as_bytes())
        .and_then(|()| write_private(&dir.join(CERT_FILE), made.cert_pem.as_bytes()))
        .map_err(|error| format!("인증서를 저장하지 못했습니다: {error}"))?;
    parse(made.cert_pem.as_bytes(), made.key_pem.as_bytes())
}

struct Generated {
    cert_pem: String,
    key_pem: String,
}

fn generate(names: &[String]) -> Result<Generated, rcgen::Error> {
    let mut sans: Vec<String> = vec!["localhost".to_owned(), "127.0.0.1".to_owned()];
    for name in names {
        if !sans.contains(name) {
            sans.push(name.clone());
        }
    }
    let mut params = rcgen::CertificateParams::new(sans)?;
    params.distinguished_name.push(rcgen::DnType::CommonName, "Kairos");
    params.distinguished_name.push(rcgen::DnType::OrganizationName, "Kairos (self-signed)");
    let today = chrono::Utc::now().date_naive();
    let ymd = |date: chrono::NaiveDate| {
        use chrono::Datelike;
        rcgen::date_time_ymd(date.year(), date.month() as u8, date.day() as u8)
    };
    params.not_before = ymd(today - chrono::Days::new(1));
    params.not_after = ymd(today + chrono::Days::new(825));
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    Ok(Generated { cert_pem: cert.pem(), key_pem: key.serialize_pem() })
}

/// Writes a secret file that only this user can read, where the OS has such a notion. On
/// Windows the file inherits the permissions of the data folder (inside the user's profile).
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = std::path::PathBuf::from(temporary);
    let _ = fs::remove_file(&temporary);
    {
        use io::Write;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&temporary, path)
}

/// The names and addresses to put in a new certificate: the bind address when it is specific,
/// this computer's name, and the addresses found on the network.
pub(crate) fn certificate_names(
    bind: SocketAddr,
    computer: Option<&str>,
    found: &[IpAddr],
) -> Vec<String> {
    let mut names = Vec::new();
    if !bind.ip().is_unspecified() {
        names.push(bind.ip().to_string());
    }
    if let Some(name) = computer {
        names.push(name.to_owned());
    }
    names.extend(found.iter().map(ToString::to_string));
    names
}

/// The TLS settings in use, replaceable while the listener runs (a rotated certificate takes
/// effect for the next connection).
#[derive(Clone)]
pub(crate) struct TlsHandle(Arc<RwLock<Arc<ServerConfig>>>);

impl TlsHandle {
    pub(crate) fn new(config: Arc<ServerConfig>) -> Self {
        Self(Arc::new(RwLock::new(config)))
    }

    pub(crate) fn replace(&self, config: Arc<ServerConfig>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = config;
    }

    fn current(&self) -> Arc<ServerConfig> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Accepts TCP connections, finishes their TLS handshakes in the background (a client that
/// stalls holds up nobody else) and hands the ready streams to the HTTP server.
pub(crate) struct TlsListener {
    ready: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    local: SocketAddr,
    accepting: JoinHandle<()>,
}

impl TlsListener {
    pub(crate) fn new(listener: TcpListener, tls: TlsHandle) -> io::Result<Self> {
        let local = listener.local_addr()?;
        let (send, ready) = mpsc::channel(32);
        let slots = Arc::new(Semaphore::new(MAX_HANDSHAKES));
        let accepting = tokio::spawn(async move {
            loop {
                let (tcp, peer) = match listener.accept().await {
                    Ok(pair) => pair,
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
                let acceptor = TlsAcceptor::from(tls.current());
                let send = send.clone();
                tokio::spawn(async move {
                    let _slot = slot;
                    if let Ok(Ok(stream)) =
                        tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await
                    {
                        let _ = send.send((stream, peer)).await;
                    }
                });
            }
        });
        Ok(Self { ready, local, accepting })
    }
}

impl Drop for TlsListener {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.ready.recv().await {
            Some(pair) => pair,
            // The accept loop only ends when the listener is dropped.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        vec!["pc-name".to_owned(), "192.168.0.7".to_owned()]
    }

    #[test]
    fn a_self_signed_certificate_is_made_once_and_kept() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first = self_signed(dir.path(), &names()).expect("made");
        assert_eq!(first.fingerprint.split(':').count(), 32);
        assert!(first.fingerprint.chars().all(|c| c.is_ascii_hexdigit() || c == ':'));
        assert_eq!(first.fingerprint, first.fingerprint.to_uppercase());
        assert!(dir.path().join(CERT_FILE).is_file() && dir.path().join(KEY_FILE).is_file());
        // A second start finds it: the fingerprint is stable.
        let again = self_signed(dir.path(), &names()).expect("loaded");
        assert_eq!(again.fingerprint, first.fingerprint);
        // The files are what the fingerprint is of.
        let loaded = from_files(&dir.path().join(CERT_FILE), &dir.path().join(KEY_FILE))
            .expect("files load");
        assert_eq!(loaded.fingerprint, first.fingerprint);
    }

    #[test]
    fn rotation_makes_a_different_certificate() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first = self_signed(dir.path(), &names()).expect("made");
        let rotated = rotate(dir.path(), &names()).expect("rotated");
        assert_ne!(rotated.fingerprint, first.fingerprint);
        let loaded = self_signed(dir.path(), &names()).expect("loaded");
        assert_eq!(loaded.fingerprint, rotated.fingerprint);
    }

    #[cfg(unix)]
    #[test]
    fn the_key_file_is_private_where_the_os_allows_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("temp dir");
        self_signed(dir.path(), &names()).expect("made");
        let mode = fs::metadata(dir.path().join(KEY_FILE)).expect("meta").permissions().mode();
        assert_eq!(mode & 0o077, 0, "group and others have no access: {mode:o}");
    }

    #[test]
    fn user_supplied_files_are_checked() {
        let dir = tempfile::tempdir().expect("temp dir");
        let made = generate(&names()).expect("generated");
        let other = generate(&names()).expect("generated");
        let write = |name: &str, text: &str| {
            let path = dir.path().join(name);
            fs::write(&path, text).expect("write");
            path
        };
        let cert = write("c.pem", &made.cert_pem);
        let key = write("k.pem", &made.key_pem);
        let identity = from_files(&cert, &key).expect("valid pair");
        assert_eq!(identity.fingerprint.len(), 95);

        // A key of another certificate.
        let wrong = write("w.pem", &other.key_pem);
        let error = from_files(&cert, &wrong).err().expect("mismatch");
        assert!(error.contains("맞지 않"), "{error}");
        // Not PEM at all.
        let junk = write("j.pem", "hello");
        assert!(from_files(&junk, &key).is_err());
        assert!(from_files(&cert, &junk).is_err());
        // A file that is not there.
        let error = from_files(&dir.path().join("none.pem"), &key).err().expect("missing");
        assert!(error.contains("열 수 없습니다"), "{error}");
        // A certificate file without a certificate in it.
        let empty = write("e.pem", "-----BEGIN NOTHING-----\nAAAA\n-----END NOTHING-----\n");
        assert!(from_files(&empty, &key).is_err());
    }

    #[test]
    fn certificate_names_use_the_bind_address_the_computer_and_found_addresses() {
        let any = SocketAddr::from(([0, 0, 0, 0], 1));
        let one = SocketAddr::from(([10, 1, 2, 3], 1));
        let found = [IpAddr::from([192, 168, 1, 9])];
        assert_eq!(certificate_names(any, None, &[]), Vec::<String>::new());
        assert_eq!(certificate_names(one, Some("pc"), &found), ["10.1.2.3", "pc", "192.168.1.9"]);
    }
}
