//! Knocks on a Hysteria2 port the way a stranger could, to find out whether UDP gets through.
//! Many providers let TCP in and quietly drop UDP.

use anyhow::{Context, Result, bail};
use blake2::{Blake2b256, Digest};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::Duration,
};
use tokio::{
    net::{UdpSocket, lookup_host},
    time::{Instant, timeout},
};

/// A version of QUIC that nobody speaks. Every server answers it with the ones it does speak.
const UNKNOWN_VERSION: [u8; 4] = [0x1a, 0x2a, 0x3a, 0x4a];
/// Servers ignore a first packet that is shorter.
const LENGTH: usize = 1200;
const SALT: usize = 8;
/// UDP packets may get lost, so no answer to one says little.
const TRIES: usize = 4;
const PATIENCE: Duration = Duration::from_millis(1500);

/// Hides a packet the way Hysteria2 servers with a password for that expect it, and undoes it.
fn mask(packet: &mut [u8], password: &str, salt: &[u8]) {
    let key = Blake2b256::new().chain_update(password).chain_update(salt).finalize();
    packet.iter_mut().zip(key.iter().cycle()).for_each(|(byte, key)| *byte ^= key);
}

/// The first packet of a connection, and the two random ids in it.
fn question(password: &str) -> (Vec<u8>, [u8; 16]) {
    let ids: [u8; 16] = rand::random();
    let mut packet = vec![0xc0];
    packet.extend(UNKNOWN_VERSION);
    for id in ids.chunks(8) {
        packet.push(8);
        packet.extend(id);
    }
    packet.resize(LENGTH, 0);
    if !password.is_empty() {
        let salt: [u8; SALT] = rand::random();
        mask(&mut packet, password, &salt);
        packet.splice(0..0, salt);
    }
    (packet, ids)
}

/// Whether this is the list of versions in answer to our packet.
fn is_answer(packet: &[u8], password: &str, ids: &[u8; 16]) -> bool {
    let mut packet = packet.to_vec();
    if !password.is_empty() {
        if packet.len() < SALT {
            return false;
        }
        let salt: Vec<u8> = packet.drain(..SALT).collect();
        mask(&mut packet, password, &salt);
    }
    // The ids come back the other way round.
    let wanted = [&[0, 0, 0, 0, 8][..], &ids[8..], &[8], &ids[..8]].concat();
    packet.len() > wanted.len() && packet[0] & 0x80 != 0 && packet[1..].starts_with(&wanted)
}

/// Returns after how many milliseconds a server with this password answered.
pub async fn knock(host: &str, port: u16, password: &str) -> Result<u64> {
    let mut found = lookup_host((host, port)).await.context("the address cannot be found")?;
    let address = found.next().context("the address cannot be found")?;
    let any: IpAddr =
        if address.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
    let socket = UdpSocket::bind((any, 0)).await?;
    socket.connect(address).await?;
    let (question, ids) = question(password);
    let mut buffer = [0; 2048];
    let mut refused = false;
    for _ in 0..TRIES {
        let started = Instant::now();
        let answer = async {
            socket.send(&question).await?;
            loop {
                let length = socket.recv(&mut buffer).await?;
                if is_answer(&buffer[..length], password, &ids) {
                    return std::io::Result::Ok(started.elapsed().as_millis() as u64);
                }
            }
        };
        match timeout(PATIENCE, answer).await {
            Ok(Ok(latency)) => return Ok(latency),
            Ok(Err(_)) => {
                refused = true;
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            Err(_) => refused = false,
        }
    }
    if refused {
        bail!("nothing listens on UDP port {port}");
    }
    bail!("no answer on UDP port {port}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers like Xray does.
    fn answer(question: &[u8], password: &str) -> Vec<u8> {
        let mut packet = question.to_vec();
        if !password.is_empty() {
            let salt: Vec<u8> = packet.drain(..SALT).collect();
            mask(&mut packet, password, &salt);
        }
        let (to, from) = (&packet[6..14], &packet[15..23]);
        let mut answer = [&[0x9f, 0, 0, 0, 0, 8][..], from, &[8], to, &[0, 0, 0, 1]].concat();
        if !password.is_empty() {
            mask(&mut answer, password, b"12345678");
            answer.splice(0..0, *b"12345678");
        }
        answer
    }

    #[tokio::test]
    async fn only_the_right_answer_counts() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buffer = [0; 2048];
            loop {
                // On Windows a socket reports here that an earlier asker is gone.
                let Ok((length, from)) = server.recv_from(&mut buffer).await else { continue };
                assert!(length >= LENGTH);
                server.send_to(b"something else", from).await.unwrap();
                server.send_to(&answer(&buffer[..length], "geheim"), from).await.unwrap();
            }
        });
        knock("127.0.0.1", port, "geheim").await.unwrap();
        // Another password makes both sides see nothing but noise.
        knock("127.0.0.1", port, "falsch").await.unwrap_err();
    }

    #[tokio::test]
    async fn a_closed_port_is_no_success() {
        knock("127.0.0.1", 9, "").await.unwrap_err();
    }
}
