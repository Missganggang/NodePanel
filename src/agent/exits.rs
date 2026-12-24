//! Finds out whether SOCKS5 servers work, and which address sites see behind them.
//!
//! It talks to them exactly like Xray does, so what works here works there.

use crate::shared::{ExitCheck, ExitSeen, ExitSpec};
use anyhow::Result;
use futures_util::{StreamExt, stream};
use rustls::{ClientConfig, pki_types::ServerName};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket, lookup_host},
    time::{Instant, timeout},
};

const AT_ONCE: usize = 64;
/// For one site. Exits are often far away and slow to answer.
const PATIENCE: Duration = Duration::from_secs(8);
const LOOKUP_PATIENCE: Duration = Duration::from_secs(2);

/// Sites that tell visitors their address. The second is only asked if the first does not work.
const SITES: [Site; 2] = [
    Site { host: "www.cloudflare.com", path: "/cdn-cgi/trace" },
    Site { host: "api.ipify.org", path: "/" },
];
/// Asked through an exit to see whether it forwards UDP.
const NAME_SERVERS: [Ipv4Addr; 2] = [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)];

struct Site {
    host: &'static str,
    path: &'static str,
}

/// Why an exit does not work, in words for the person who rented it. The web interface
/// translates them.
type Trouble = &'static str;
const NO_SUCH_NAME: Trouble = "The name of the SOCKS5 server cannot be found";
const SILENT: Trouble = "The SOCKS5 server does not answer";
const PORT_CLOSED: Trouble = "The SOCKS5 server refuses connections on this port";
const NOT_SOCKS: Trouble = "There is no SOCKS5 server at this address";
const LOGIN_WRONG: Trouble = "The SOCKS5 server refuses the user name or password";
const LOGIN_NEEDED: Trouble = "The SOCKS5 server wants a user name and password";
const NO_WAY_OUT: Trouble =
    "The login works, but the SOCKS5 server opens no connections. Its traffic may be used up.";

/// For the panel's messages to its admins.
pub fn in_chinese(trouble: &str) -> Option<&'static str> {
    Some(match trouble {
        NO_SUCH_NAME => "找不到该 SOCKS5 服务器的域名",
        SILENT => "SOCKS5 服务器没有响应",
        PORT_CLOSED => "SOCKS5 服务器拒绝此端口的连接",
        NOT_SOCKS => "该地址上没有 SOCKS5 服务器",
        LOGIN_WRONG => "SOCKS5 服务器拒绝了用户名或密码",
        LOGIN_NEEDED => "SOCKS5 服务器需要用户名和密码",
        NO_WAY_OUT => "登录成功，但 SOCKS5 服务器无法建立连接，可能是流量已用完",
        _ => return None,
    })
}

pub async fn check(exits: Vec<ExitSpec>, complete: bool) -> Result<Vec<ExitCheck>> {
    let tls = Arc::new(crate::tls::client_config(&[])?);
    Ok(stream::iter(exits)
        .map(|exit| {
            let tls = tls.clone();
            async move { check_one(&exit, complete, tls).await }
        })
        .buffer_unordered(AT_ONCE)
        .collect()
        .await)
}

async fn check_one(exit: &ExitSpec, complete: bool, tls: Arc<ClientConfig>) -> ExitCheck {
    let mut result = ExitCheck { id: exit.id, ..Default::default() };
    for site in &SITES {
        let visit = async {
            let started = Instant::now();
            let mut stream = log_in(exit).await?;
            request(&mut stream, CONNECT, Some(site.host)).await?;
            let latency = started.elapsed();
            let seen = if complete { Some(ask(stream, site, tls.clone()).await?) } else { None };
            Ok((latency, seen))
        };
        match timeout(PATIENCE, visit).await.unwrap_or(Err(SILENT)) {
            Ok((latency, seen)) => {
                result.error = None;
                result.latency_ms = latency.as_millis() as u64;
                result.seen = seen;
                break;
            }
            Err(trouble) => {
                result.error = Some(trouble.into());
                // Another site only helps where the way to this one is closed.
                if ![NO_WAY_OUT, SILENT].contains(&trouble) {
                    break;
                }
            }
        }
    }
    if let Some(seen) = &mut result.seen {
        seen.udp = timeout(PATIENCE, forwards_udp(exit)).await.unwrap_or(false);
    }
    result
}

/// Whatever goes wrong while talking to the server, seen from the step it happens in.
fn read_error(error: io::Error, closed: Trouble) -> Trouble {
    match error.kind() {
        io::ErrorKind::UnexpectedEof
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::BrokenPipe => closed,
        _ => SILENT,
    }
}

/// Connects to the SOCKS5 server and logs in.
async fn log_in(exit: &ExitSpec) -> Result<TcpStream, Trouble> {
    let addresses: Vec<SocketAddr> =
        lookup_host((exit.host.as_str(), exit.port)).await.map_err(|_| NO_SUCH_NAME)?.collect();
    let mut stream = TcpStream::connect(&addresses[..]).await.map_err(|e| match e.kind() {
        io::ErrorKind::ConnectionRefused => PORT_CLOSED,
        _ => SILENT,
    })?;
    let with_password = !exit.username.is_empty();
    let method = if with_password { 2 } else { 0 };
    stream.write_all(&[5, 1, method]).await.map_err(|e| read_error(e, NOT_SOCKS))?;
    let mut answer = [0; 2];
    stream.read_exact(&mut answer).await.map_err(|e| read_error(e, NOT_SOCKS))?;
    match answer {
        [5, m] if m == method => {}
        [5, _] if with_password => return Err(LOGIN_WRONG),
        [5, _] => return Err(LOGIN_NEEDED),
        _ => return Err(NOT_SOCKS),
    }
    if with_password {
        let (name, password) = (exit.username.as_bytes(), exit.password.as_bytes());
        let login = [&[1, name.len() as u8], name, &[password.len() as u8], password].concat();
        stream.write_all(&login).await.map_err(|e| read_error(e, LOGIN_WRONG))?;
        stream.read_exact(&mut answer).await.map_err(|e| read_error(e, LOGIN_WRONG))?;
        if answer[1] != 0 {
            return Err(LOGIN_WRONG);
        }
    }
    Ok(stream)
}

const CONNECT: u8 = 1;
const FORWARD_UDP: u8 = 3;

/// Asks for a connection to a site, or for a port that forwards UDP. Returns the address the
/// server names.
async fn request(
    stream: &mut TcpStream,
    command: u8,
    site: Option<&str>,
) -> Result<(IpAddr, u16), Trouble> {
    let mut message = vec![5, command, 0];
    match site {
        Some(host) => {
            message.extend([3, host.len() as u8]);
            message.extend(host.as_bytes());
            message.extend(443u16.to_be_bytes());
        }
        None => message.extend([1, 0, 0, 0, 0, 0, 0]),
    }
    stream.write_all(&message).await.map_err(|e| read_error(e, NO_WAY_OUT))?;
    let mut head = [0; 4];
    stream.read_exact(&mut head).await.map_err(|e| read_error(e, NO_WAY_OUT))?;
    if head[1] != 0 {
        return Err(NO_WAY_OUT);
    }
    read_address(stream, head[3]).await.map_err(|e| read_error(e, NO_WAY_OUT))
}

async fn read_address(from: &mut (impl AsyncRead + Unpin), kind: u8) -> io::Result<(IpAddr, u16)> {
    let ip = match kind {
        1 => {
            let mut ip = [0; 4];
            from.read_exact(&mut ip).await?;
            ip.into()
        }
        4 => {
            let mut ip = [0; 16];
            from.read_exact(&mut ip).await?;
            ip.into()
        }
        _ => {
            let mut name = vec![0; from.read_u8().await?.into()];
            from.read_exact(&mut name).await?;
            // A name says nothing useful here.
            Ipv4Addr::UNSPECIFIED.into()
        }
    };
    Ok((ip, from.read_u16().await?))
}

/// Asks a site which address it sees.
async fn ask(stream: TcpStream, site: &Site, tls: Arc<ClientConfig>) -> Result<ExitSeen, Trouble> {
    let name = ServerName::try_from(site.host).expect("a valid name");
    let answer = async {
        let mut stream = tokio_rustls::TlsConnector::from(tls).connect(name, stream).await?;
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: curl/8.0\r\nAccept: */*\r\nConnection: close\r\n\r\n",
            site.path, site.host
        );
        stream.write_all(request.as_bytes()).await?;
        let mut answer = vec![];
        // Some servers cut the line without saying goodbye. What has arrived by then counts.
        let _ = stream.take(16 * 1024).read_to_end(&mut answer).await;
        io::Result::Ok(answer)
    };
    let answer = answer.await.map_err(|_| NO_WAY_OUT)?;
    read_answer(&String::from_utf8_lossy(&answer)).ok_or(NO_WAY_OUT)
}

/// Either `ip=…` and `loc=…` among other lines, or the bare address.
fn read_answer(answer: &str) -> Option<ExitSeen> {
    let (_, body) = answer.split_once("\r\n\r\n")?;
    let value = |key: &str| body.lines().find_map(|l| l.strip_prefix(key)).map(str::trim);
    let ip: IpAddr = value("ip=").unwrap_or(body.trim()).parse().ok()?;
    let country = value("loc=")
        .filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase()) && *c != "XX");
    Some(ExitSeen { ip: ip.to_string(), country: country.unwrap_or_default().into(), udp: false })
}

/// Looks a name up through the exit, which only works if it forwards UDP.
async fn forwards_udp(exit: &ExitSpec) -> bool {
    let attempt = async {
        let mut stream = log_in(exit).await.ok()?;
        let (ip, port) = request(&mut stream, FORWARD_UDP, None).await.ok()?;
        let ip = if ip.is_unspecified() { stream.peer_addr().ok()?.ip() } else { ip };
        let any: IpAddr =
            if ip.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
        let socket = UdpSocket::bind((any, 0)).await.ok()?;
        socket.connect((ip, port)).await.ok()?;

        let id: [u8; 2] = rand::random();
        // One question for the IPv4 address of example.com.
        let mut query = [&id[..], &[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]].concat();
        query.extend(b"\x07example\x03com\0\0\x01\0\x01");
        for _ in 0..2 {
            for server in NAME_SERVERS {
                let head = [&[0, 0, 0, 1], &server.octets()[..], &53u16.to_be_bytes()].concat();
                socket.send(&[&head[..], &query].concat()).await.ok()?;
            }
            let mut answer = [0; 1500];
            let reading = async {
                loop {
                    let n = socket.recv(&mut answer).await.ok()?;
                    let head = if answer[3] == 4 { 22 } else { 10 };
                    // The same question, now marked as an answer.
                    if n > head + 2 && answer[head..head + 2] == id && answer[head + 2] & 0x80 != 0
                    {
                        return Some(());
                    }
                }
            };
            if let Ok(answered) = timeout(LOOKUP_PATIENCE, reading).await {
                return answered;
            }
        }
        None
    };
    attempt.await.is_some()
}

#[cfg(test)]
#[path = "../../tests/socks/mod.rs"]
mod socks;

#[cfg(test)]
mod tests {
    use super::{socks::Socks, *};
    use crate::tls;
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    use tokio::net::TcpListener;

    fn exit(server: &Socks, username: &str, password: &str) -> ExitSpec {
        ExitSpec {
            id: 7,
            host: "127.0.0.1".into(),
            port: server.port,
            username: username.into(),
            password: password.into(),
            udp: false,
        }
    }

    fn any_tls() -> Arc<ClientConfig> {
        Arc::new(tls::client_config(&[]).unwrap())
    }

    /// Answers like the real site, with the address it sees. Returns its port and key.
    async fn site(answer: fn(IpAddr) -> String) -> (u16, String) {
        let name = SITES[0].host.to_string();
        let cert = rcgen::generate_simple_self_signed([name]).unwrap();
        let der = cert.cert.der().clone();
        let pin = tls::public_key_pin(&der).unwrap();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()));
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(tls::crypto_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![der], key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (stream, visitor) = listener.accept().await.unwrap();
                let Ok(mut stream) = acceptor.accept(stream).await else { continue };
                let _ = stream.read(&mut [0; 1000]).await;
                let _ = stream.write_all(answer(visitor.ip()).as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        (port, pin)
    }

    #[tokio::test]
    async fn a_complete_check_tells_what_sites_see() {
        let answer =
            |ip| format!("HTTP/1.1 200 OK\r\n\r\nfl=1\nip={ip}\nts=2\nloc=JP\ntls=TLSv1.3\n");
        let (port, pin) = site(answer).await;
        let tls = Arc::new(tls::client_config(&[pin]).unwrap());
        for udp in [true, false] {
            let server = Socks::start("anna", "p@ss:1", [127, 0, 0, 9], udp).await;
            server.redirect("www.cloudflare.com:443", port);
            server.answer_lookups();
            let found = check_one(&exit(&server, "anna", "p@ss:1"), true, tls.clone()).await;
            let seen = ExitSeen { ip: "127.0.0.9".into(), country: "JP".into(), udp };
            assert_eq!((found.id, found.error, found.seen), (7, None, Some(seen)));
        }
    }

    #[tokio::test]
    async fn what_does_not_work_is_named() {
        let server = Socks::start("anna", "secret", [127, 0, 0, 9], false).await;
        server.redirect("www.cloudflare.com:443", server.port);
        let trouble = async |exit: ExitSpec| check_one(&exit, false, any_tls()).await.error;
        assert_eq!(trouble(exit(&server, "anna", "secret")).await, None);
        assert_eq!(trouble(exit(&server, "anna", "wrong")).await.unwrap(), LOGIN_WRONG);
        assert_eq!(trouble(exit(&server, "", "")).await.unwrap(), LOGIN_NEEDED);

        let open = Socks::start("", "", [127, 0, 0, 9], false).await;
        assert_eq!(trouble(exit(&open, "anna", "secret")).await.unwrap(), LOGIN_WRONG);
        // Nothing listens where it wants to go.
        open.redirect("www.cloudflare.com:443", 1);
        open.redirect("api.ipify.org:443", 1);
        assert_eq!(trouble(exit(&open, "", "")).await.unwrap(), NO_WAY_OUT);

        let (web, _) = site(|_| "HTTP/1.1 400 Bad Request\r\n\r\n".into()).await;
        let wrong = ExitSpec { port: web, ..exit(&server, "a", "b") };
        assert_eq!(trouble(wrong).await.unwrap(), NOT_SOCKS);
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        let gone = ExitSpec { port: closed, ..exit(&server, "a", "b") };
        assert_eq!(trouble(gone).await.unwrap(), PORT_CLOSED);
        let typo = ExitSpec { host: "no-such-host.invalid".into(), ..exit(&server, "a", "b") };
        assert_eq!(trouble(typo).await.unwrap(), NO_SUCH_NAME);
    }

    #[test]
    fn answers_of_both_sites_are_understood() {
        let seen = |body: &str| read_answer(&format!("HTTP/1.1 200 OK\r\nA: b\r\n\r\n{body}"));
        let found = seen("h=x\nip=2001:db8::1\nloc=T1\n").unwrap();
        assert_eq!((found.ip.as_str(), found.country.as_str()), ("2001:db8::1", ""));
        assert_eq!(seen("203.0.113.9\n").unwrap().ip, "203.0.113.9");
        assert!(seen("<html>blocked</html>").is_none() && read_answer("").is_none());
    }

    /// Needs the internet, so it only runs on request: `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn the_real_sites_answer() {
        let server = Socks::start("a", "b", [0, 0, 0, 0], true).await;
        for site in &SITES {
            let mut stream = log_in(&exit(&server, "a", "b")).await.unwrap();
            request(&mut stream, CONNECT, Some(site.host)).await.unwrap();
            let seen = ask(stream, site, any_tls()).await.unwrap();
            assert!(!seen.ip.is_empty(), "{seen:?}");
        }
        assert!(forwards_udp(&exit(&server, "a", "b")).await);
    }
}
