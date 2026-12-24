//! Helpers for tests that run the real Xray, as server and as customer.
//!
//! Set `XRAY_BIN` to an Xray binary to run them; without it they are skipped. If it is not the
//! default version, set `XRAY_VERSION` to its number and `XRAY_CLIENT_BIN` to a current binary:
//! older ones do not understand the customers' configuration used here.
#![allow(dead_code)]

pub mod telegram;

use nodepanel::{
    shared::{InboundSpec, Protocol, UserSpec},
    xray::keys,
};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU16, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
};

pub fn version() -> String {
    std::env::var("XRAY_VERSION")
        .unwrap_or_else(|_| nodepanel::xray::release::DEFAULT_VERSION.into())
}

pub fn xray() -> Option<PathBuf> {
    let path = std::env::var_os("XRAY_BIN").map(PathBuf::from);
    if path.is_none() {
        eprintln!("skipped: set XRAY_BIN to run this test against a real Xray");
    }
    path
}

pub struct TempDir(pub PathBuf);

impl TempDir {
    /// Below the build directory, so `cargo clean` takes along what a test left behind: Windows
    /// does not delete a program that is still running.
    pub fn new(name: &str) -> Self {
        // Short, because the path of a socket file may only have about a hundred characters.
        let id = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Puts the binary where the agent expects an installed version.
pub fn install_xray(source: &Path, dir: &Path) {
    let target = dir.join("xray").join(version());
    std::fs::create_dir_all(&target).unwrap();
    let name = source.file_name().unwrap();
    for file in [name, "geoip.dat".as_ref(), "geosite.dat".as_ref()] {
        let (from, to) = (source.with_file_name(file), target.join(file));
        // A link takes no space, but it only works on the same disk.
        if std::fs::hard_link(&from, &to).is_err() {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

/// This machine's own network address. Xray does not count devices on 127.0.0.1.
pub fn lan_ip() -> IpAddr {
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("192.0.2.1:9").unwrap();
    socket.local_addr().unwrap().ip()
}

/// A port nobody uses over TCP or UDP, and no other test gets. It is not one of those that
/// systems take for outgoing connections, so it is still free when the test opens it.
pub fn free_port() -> u16 {
    static NEXT: LazyLock<AtomicU16> =
        LazyLock::new(|| AtomicU16::new(rand::random_range(10_000..30_000)));
    loop {
        let port = NEXT.fetch_add(1, Ordering::Relaxed);
        let any = (Ipv4Addr::UNSPECIFIED, port);
        if std::net::TcpListener::bind(any).is_ok() && UdpSocket::bind(any).is_ok() {
            return port;
        }
    }
}

#[allow(unused_imports)]
pub use nodepanel::xray::keys::{KeyPair, generate as keys};

pub fn user(key: &str) -> UserSpec {
    UserSpec { key: key.into(), uuid: uuid::Uuid::new_v4().to_string() }
}

/// A local website for REALITY to borrow, so tests do not depend on the internet.
pub async fn decoy_site() -> SocketAddr {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["decoy.example".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    // REALITY needs a site that picks X25519 straight away.
    let provider = rustls::crypto::CryptoProvider {
        kx_groups: vec![rustls::crypto::ring::kx_group::X25519],
        ..nodepanel::tls::crypto_provider()
    };
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key.serialize_der().try_into().unwrap())
        .unwrap();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(mut tls) = acceptor.accept(stream).await {
                    let _ = tls.read(&mut [0; 1024]).await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });
    addr
}

/// The internet as far as the tests are concerned. Send `get <n>\n` to receive n bytes and `who\n`
/// for the address you seem to come from; anything else is echoed, so a connection can be held
/// open and checked.
pub async fn origin() -> SocketAddr {
    origin_at(lan_ip()).await
}

pub async fn origin_at(ip: IpAddr) -> SocketAddr {
    let listener = TcpListener::bind((ip, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, visitor)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buffer = [0u8; 4096];
                while let Ok(n @ 1..) = stream.read(&mut buffer).await {
                    let text = String::from_utf8_lossy(&buffer[..n]).to_string();
                    let reply = match text.strip_prefix("get ").and_then(|t| t.trim().parse().ok())
                    {
                        Some(size) => vec![b'x'; size],
                        None if text == "who\n" => format!("{}\n", visitor.ip()).into_bytes(),
                        None => buffer[..n].to_vec(),
                    };
                    if stream.write_all(&reply).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    addr
}

/// The same over UDP, where every question is `who`.
pub async fn udp_origin_at(ip: IpAddr) -> SocketAddr {
    let socket = tokio::net::UdpSocket::bind((ip, 0)).await.unwrap();
    let addr = socket.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            // Windows reports here that an answer did not arrive.
            let Ok((_, visitor)) = socket.recv_from(&mut [0; 1000]).await else { continue };
            let _ = socket.send_to(visitor.ip().to_string().as_bytes(), visitor).await;
        }
    });
    addr
}

pub fn inbound(
    tag: &str,
    port: u16,
    keys: &KeyPair,
    decoy: SocketAddr,
    users: Vec<UserSpec>,
) -> InboundSpec {
    let protocol = Protocol::Vless {
        dest: decoy.to_string(),
        server_names: vec!["decoy.example".into()],
        private_key: keys.private.clone(),
        short_ids: vec!["0123456789abcdef".into()],
        flow: "xtls-rprx-vision".into(),
    };
    InboundSpec { tag: tag.into(), listen: String::new(), port, users, protocol }
}

/// A Hysteria2 listener and the fingerprint its customers know it by.
pub fn hysteria(tag: &str, port: u16, obfs: &str, users: Vec<UserSpec>) -> (InboundSpec, String) {
    let (certificate, certificate_key) = keys::certificate("decoy.example").unwrap();
    let fingerprint = keys::fingerprint(&certificate).unwrap();
    let protocol = Protocol::Hysteria {
        server_name: "decoy.example".into(),
        certificate,
        certificate_key,
        obfs: obfs.into(),
    };
    (InboundSpec { tag: tag.into(), listen: String::new(), port, users, protocol }, fingerprint)
}

/// A customer's device: Xray as a client, reached through a local SOCKS port.
pub struct Device {
    _process: Child,
    _dir: TempDir,
    socks: SocketAddr,
}

impl Device {
    pub async fn connect(xray: &Path, server_port: u16, public_key: &str, user: &UserSpec) -> Self {
        Self::connect_with(xray, server_port, public_key, "0123456789abcdef", user).await
    }

    pub async fn connect_with(
        xray: &Path,
        server_port: u16,
        public_key: &str,
        short_id: &str,
        user: &UserSpec,
    ) -> Self {
        let server = json!({
            "protocol": "vless",
            "settings": {
                "address": lan_ip().to_string(), "port": server_port,
                "id": user.uuid, "encryption": "none", "flow": "xtls-rprx-vision"
            },
            "streamSettings": {
                "network": "raw", "security": "reality",
                "realitySettings": {
                    "fingerprint": "chrome", "serverName": "decoy.example",
                    "publicKey": public_key, "shortId": short_id
                }
            }
        });
        Self::start(xray, server).await
    }

    /// Over UDP, with what a Hysteria2 link says.
    pub async fn connect_hysteria(
        xray: &Path,
        server_port: u16,
        fingerprint: &str,
        obfs: &str,
        user: &UserSpec,
    ) -> Self {
        let mut stream = json!({
            "network": "hysteria", "security": "tls",
            "tlsSettings": {
                "alpn": ["h3"], "serverName": "decoy.example", "pinnedPeerCertSha256": fingerprint
            },
            "hysteriaSettings": { "version": 2, "auth": user.uuid }
        });
        if !obfs.is_empty() {
            stream["finalmask"] =
                json!({ "udp": [{ "type": "salamander", "settings": { "password": obfs } }] });
        }
        let settings =
            json!({ "version": 2, "address": lan_ip().to_string(), "port": server_port });
        let server =
            json!({ "protocol": "hysteria", "settings": settings, "streamSettings": stream });
        Self::start(xray, server).await
    }

    async fn start(xray: &Path, server: Value) -> Self {
        let dir = TempDir::new("device");
        let socks = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let config = json!({
            "log": { "loglevel": "warning" },
            "inbounds": [{
                "listen": "127.0.0.1", "port": socks.port(), "protocol": "socks",
                "settings": { "udp": true, "ip": "127.0.0.1" }
            }],
            "outbounds": [server]
        });
        let path = dir.0.join("client.json");
        std::fs::write(&path, config.to_string()).unwrap();
        let app = std::env::var_os("XRAY_CLIENT_BIN").unwrap_or_else(|| xray.into());
        let mut process = Command::new(app)
            .args(["run", "-c"])
            .arg(&path)
            .stdout(std::fs::File::create(dir.0.join("client.log")).unwrap())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let ready = async {
            loop {
                if process.try_wait().unwrap().is_some() {
                    return false;
                }
                if TcpStream::connect(socks).await.is_ok() {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let ready = tokio::time::timeout(Duration::from_secs(10), ready).await.unwrap_or(false);
        let log = std::fs::read_to_string(dir.0.join("client.log")).unwrap_or_default();
        assert!(ready, "the client did not start:\n{log}");
        Self { _process: process, _dir: dir, socks }
    }

    /// Opens a connection through the proxy, as an app on the device would.
    pub async fn open(&self, target: SocketAddr) -> std::io::Result<TcpStream> {
        let IpAddr::V4(ip) = target.ip() else { panic!("tests use IPv4") };
        limited(self.socks_connect(&[&[1], &ip.octets()[..]].concat(), target.port())).await
    }

    async fn socks_connect(&self, address: &[u8], port: u16) -> std::io::Result<TcpStream> {
        let mut stream = TcpStream::connect(self.socks).await?;
        stream.write_all(&[5, 1, 0]).await?;
        stream.read_exact(&mut [0; 2]).await?;
        let request = [&[5, 1, 0], address, &port.to_be_bytes()].concat();
        stream.write_all(&request).await?;
        stream.read_exact(&mut [0; 10]).await?;
        Ok(stream)
    }

    pub async fn download(&self, target: SocketAddr, size: usize) -> std::io::Result<usize> {
        let mut stream = self.open(target).await?;
        stream.write_all(format!("get {size}\n").as_bytes()).await?;
        let mut data = vec![0; size];
        limited(stream.read_exact(&mut data)).await?;
        Ok(size)
    }

    pub async fn works(&self, target: SocketAddr) -> bool {
        self.download(target, 1000).await.is_ok()
    }

    /// The same for a site that the app asks for by its name.
    pub async fn finds(&self, name: &str, port: u16) -> bool {
        let address = [&[3, name.len() as u8], name.as_bytes()].concat();
        let asking = async {
            let mut stream = limited(self.socks_connect(&address, port)).await?;
            stream.write_all(b"get 1000\n").await?;
            limited(stream.read_exact(&mut [0; 1000])).await
        };
        asking.await.is_ok()
    }

    /// The address a site sees; empty if there is no way there.
    pub async fn seen_as(&self, target: SocketAddr) -> String {
        let asking = async {
            let mut stream = self.open(target).await?;
            stream.write_all(b"who\n").await?;
            let mut reply = [0; 100];
            let n = limited(stream.read(&mut reply)).await?;
            std::io::Result::Ok(String::from_utf8_lossy(&reply[..n]).trim().to_string())
        };
        asking.await.unwrap_or_default()
    }

    /// Sends one message over UDP and waits for an answer.
    pub async fn ask_udp(&self, target: SocketAddr, message: &[u8]) -> std::io::Result<Vec<u8>> {
        let IpAddr::V4(ip) = target.ip() else { panic!("tests use IPv4") };
        let mut stream = TcpStream::connect(self.socks).await?;
        stream.write_all(&[5, 1, 0]).await?;
        stream.read_exact(&mut [0; 2]).await?;
        stream.write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        let mut reply = [0; 10];
        limited(stream.read_exact(&mut reply)).await?;
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
        socket.connect(("127.0.0.1", u16::from_be_bytes([reply[8], reply[9]]))).await?;
        let head = [&[0, 0, 0, 1], &ip.octets()[..], &target.port().to_be_bytes()].concat();
        socket.send(&[&head, message].concat()).await?;
        let mut reply = [0; 2000];
        let n = limited(socket.recv(&mut reply)).await?;
        Ok(reply[10..n].to_vec())
    }
}

/// No single network step may take longer than this, so a broken test fails instead of hanging.
async fn limited<T>(step: impl Future<Output = std::io::Result<T>>) -> std::io::Result<T> {
    tokio::time::timeout(Duration::from_secs(4), step)
        .await
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))?
}

/// Whether an open connection still carries data both ways.
pub async fn alive(stream: &mut TcpStream) -> bool {
    let round_trip = async {
        stream.write_all(b"ping").await?;
        let mut reply = [0; 4];
        stream.read_exact(&mut reply).await?;
        std::io::Result::Ok(&reply == b"ping")
    };
    limited(round_trip).await.unwrap_or(false)
}
