//! A SOCKS5 server for tests. Each one leaves from its own local address, so the site at the
//! other end can tell which of them a visitor came through.

#![allow(dead_code)]

use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpSocket, TcpStream, UdpSocket},
};

#[derive(Clone)]
pub struct Socks {
    pub port: u16,
    shared: Arc<Shared>,
}

struct Shared {
    username: String,
    password: String,
    leave_from: Ipv4Addr,
    udp: bool,
    /// Where a name leads instead of its real address.
    redirects: Mutex<HashMap<String, u16>>,
    answer_lookups: Mutex<bool>,
    log: Mutex<Vec<String>>,
}

impl Socks {
    /// Without a user name it lets everyone in, but nobody who offers a password.
    pub async fn start(username: &str, password: &str, leave_from: [u8; 4], udp: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shared = Arc::new(Shared {
            username: username.into(),
            password: password.into(),
            leave_from: leave_from.into(),
            udp,
            redirects: Mutex::default(),
            answer_lookups: Mutex::default(),
            log: Mutex::default(),
        });
        let server = Self { port: listener.local_addr().unwrap().port(), shared: shared.clone() };
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let shared = shared.clone();
                tokio::spawn(async move {
                    let _ = shared.serve(stream).await;
                });
            }
        });
        server
    }

    pub fn redirect(&self, target: &str, port: u16) {
        self.shared.redirects.lock().unwrap().insert(target.into(), port);
    }

    /// Plays every name server itself.
    pub fn answer_lookups(&self) {
        *self.shared.answer_lookups.lock().unwrap() = true;
    }

    /// Everything asked of it so far, such as `tcp 127.0.0.1:80`.
    pub fn log(&self) -> Vec<String> {
        self.shared.log.lock().unwrap().clone()
    }
}

impl Shared {
    async fn serve(&self, mut stream: TcpStream) -> io::Result<()> {
        let mut head = [0; 2];
        stream.read_exact(&mut head).await?;
        let mut methods = vec![0; head[1].into()];
        stream.read_exact(&mut methods).await?;
        let method = if self.username.is_empty() { 0 } else { 2 };
        if !methods.contains(&method) {
            return stream.write_all(&[5, 0xFF]).await;
        }
        stream.write_all(&[5, method]).await?;
        if method == 2 {
            let _version = stream.read_u8().await?;
            let name = short_text(&mut stream).await?;
            let password = short_text(&mut stream).await?;
            let ok = (name, password) == (self.username.clone(), self.password.clone());
            stream.write_all(&[1, u8::from(!ok)]).await?;
            if !ok {
                return Ok(());
            }
        }
        let mut request = [0; 4];
        stream.read_exact(&mut request).await?;
        let host = match request[3] {
            1 => Ipv4Addr::from(stream.read_u32().await?).to_string(),
            3 => short_text(&mut stream).await?,
            _ => return stream.write_all(&reply(8, 0)).await,
        };
        let target = format!("{host}:{}", stream.read_u16().await?);
        match request[1] {
            1 => self.connect(stream, target).await,
            3 if self.udp => self.forward(stream).await,
            _ => stream.write_all(&reply(7, 0)).await,
        }
    }

    async fn connect(&self, mut stream: TcpStream, target: String) -> io::Result<()> {
        self.log.lock().unwrap().push(format!("tcp {target}"));
        let redirect = self.redirects.lock().unwrap().get(&target).copied();
        let address = match redirect {
            Some(port) => SocketAddr::from(([127, 0, 0, 1], port)),
            None => tokio::net::lookup_host(target).await?.find(SocketAddr::is_ipv4).unwrap(),
        };
        let socket = TcpSocket::new_v4()?;
        socket.bind((self.leave_from, 0).into())?;
        match socket.connect(address).await {
            Ok(mut site) => {
                stream.write_all(&reply(0, 0)).await?;
                copy_bidirectional(&mut stream, &mut site).await?;
                Ok(())
            }
            Err(_) => stream.write_all(&reply(5, 0)).await,
        }
    }

    async fn forward(&self, mut stream: TcpStream) -> io::Result<()> {
        let near = UdpSocket::bind("127.0.0.1:0").await?;
        let far = UdpSocket::bind((self.leave_from, 0)).await?;
        // Like most of them it leaves it to the client to know the address.
        stream.write_all(&reply(0, near.local_addr()?.port())).await?;
        let (mut out, mut back) = ([0; 2000], [0; 2000]);
        let mut client = None;
        loop {
            tokio::select! {
                // The connection ends, and the forwarding with it.
                _ = stream.read_u8() => return Ok(()),
                got = near.recv_from(&mut out) => {
                    let (n, from) = got?;
                    client = Some(from);
                    let ip = Ipv4Addr::new(out[4], out[5], out[6], out[7]);
                    let port = u16::from_be_bytes([out[8], out[9]]);
                    self.log.lock().unwrap().push(format!("udp {ip}:{port}"));
                    if *self.answer_lookups.lock().unwrap() {
                        out[12] |= 0x80;
                        near.send_to(&out[..n], from).await?;
                    } else {
                        far.send_to(&out[10..n], (ip, port)).await?;
                    }
                }
                got = far.recv_from(&mut back) => {
                    let (n, SocketAddr::V4(from)) = got? else { continue };
                    let head = [&[0, 0, 0, 1], &from.ip().octets()[..], &from.port().to_be_bytes()];
                    if let Some(client) = client {
                        near.send_to(&[&head.concat(), &back[..n]].concat(), client).await?;
                    }
                }
            }
        }
    }
}

fn reply(code: u8, port: u16) -> Vec<u8> {
    [&[5, code, 0, 1, 0, 0, 0, 0], &port.to_be_bytes()[..]].concat()
}

async fn short_text(stream: &mut TcpStream) -> io::Result<String> {
    let mut text = vec![0; stream.read_u8().await?.into()];
    stream.read_exact(&mut text).await?;
    Ok(String::from_utf8_lossy(&text).into())
}
