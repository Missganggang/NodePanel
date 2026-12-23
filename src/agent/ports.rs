//! Whether a listener can have its port.
//!
//! One whose port is taken opens by itself once the other program is gone. It must not get in the
//! way of a program that only restarts, though: whoever moves over from 3x-ui still has customers
//! there, and none of them could connect if its Xray came back and found the port gone.

use super::core::write_private;
use std::{
    collections::BTreeMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::net::TcpSocket;
use tracing::warn;

const FILE: &str = "taken-ports.json";
const UNITS: &str = "/etc/systemd/system";

pub struct Ports {
    file: PathBuf,
    units: PathBuf,
    /// Ports another program held, and when that was last seen. Kept across restarts, so after a
    /// reboot it does not matter who starts first.
    taken: BTreeMap<u16, Instant>,
}

impl Ports {
    pub fn load(dir: &Path) -> Self {
        let file = dir.join(FILE);
        let ports: Vec<u16> = std::fs::read(&file)
            .ok()
            .and_then(|s| serde_json::from_slice(&s).ok())
            .unwrap_or_default();
        let now = Instant::now();
        Self { file, units: UNITS.into(), taken: ports.into_iter().map(|p| (p, now)).collect() }
    }

    /// Why a listener cannot have its port now, asked before Xray tries to open it.
    pub fn problem(&mut self, listen: &str, port: u16) -> Option<String> {
        let in_use = format!("port {port} is already used by another program on this server");
        match try_port(listen, port) {
            Ok(()) => {
                let pause = self.pause();
                if self.taken.get(&port).is_some_and(|seen| seen.elapsed() < pause) {
                    return Some(in_use);
                }
                if self.taken.remove(&port).is_some() {
                    self.save();
                }
                None
            }
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                if self.taken.insert(port, Instant::now()).is_none() {
                    self.save();
                }
                Some(in_use)
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                Some(format!("not allowed to open port {port}"))
            }
            Err(e) => Some(format!("cannot open port {port}: {e}")),
        }
    }

    /// Whether a port is with another program.
    pub fn is_taken(&self, port: u16) -> bool {
        self.taken.contains_key(&port)
    }

    /// How long a port must have been free before it counts as given up. While 3x-ui is switched
    /// on, it may be getting an update, or this server has just booted.
    fn pause(&self) -> Duration {
        let link = self.units.join("multi-user.target.wants/x-ui.service");
        Duration::from_secs(if link.symlink_metadata().is_ok() { 120 } else { 3 })
    }

    fn save(&self) {
        let ports: Vec<u16> = self.taken.keys().copied().collect();
        if let Err(e) = write_private(&self.file, &ports) {
            warn!("cannot remember the ports of other programs: {e:#}");
        }
    }
}

/// Reserves the port for a moment without listening on it, which bothers nobody who opens it at
/// the same time.
fn try_port(listen: &str, port: u16) -> io::Result<()> {
    let ip = match listen {
        "" => IpAddr::from(Ipv4Addr::UNSPECIFIED),
        address => address.parse().map_err(io::Error::other)?,
    };
    let socket = if ip.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
    // Old connections on the port do not matter. On Windows this would allow taking it by force.
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind(SocketAddr::new(ip, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, net::TcpListener};

    const HERE: &str = "127.0.0.1";

    fn empty_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("np-ports-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    fn load(dir: &Path) -> Ports {
        Ports { units: dir.into(), ..Ports::load(dir) }
    }

    fn let_pass(ports: &mut Ports, port: u16, seconds: u64) {
        let seen = Instant::now().checked_sub(Duration::from_secs(seconds)).unwrap();
        ports.taken.insert(port, seen);
    }

    fn other_program() -> (TcpListener, u16) {
        let listener = TcpListener::bind((HERE, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    #[tokio::test]
    async fn a_port_stays_with_3x_ui_until_that_is_switched_off() {
        let dir = empty_dir();
        let link = dir.join("multi-user.target.wants").join("x-ui.service");
        fs::create_dir(link.parent().unwrap()).unwrap();
        fs::write(&link, "").unwrap();

        let (other, port) = other_program();
        let mut ports = load(&dir);
        assert!(ports.problem(HERE, port).unwrap().contains("already used by another program"));
        assert!(ports.is_taken(port));
        drop(other);
        let_pass(&mut ports, port, 60);
        assert!(ports.problem(HERE, port).is_some(), "it gets an update");
        let mut ports = load(&dir);
        assert!(ports.problem(HERE, port).is_some(), "the agent came up first after a reboot");

        fs::remove_file(&link).unwrap();
        let_pass(&mut ports, port, 4);
        assert_eq!(ports.problem(HERE, port), None);
        assert!(!ports.is_taken(port) && !load(&dir).is_taken(port));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn any_other_program_gets_a_moment_to_restart() {
        let dir = empty_dir();
        let (other, port) = other_program();
        let mut ports = load(&dir);
        assert!(ports.problem(HERE, port).is_some());
        drop(other);
        assert!(ports.problem(HERE, port).is_some());
        let_pass(&mut ports, port, 4);
        assert_eq!(ports.problem(HERE, port), None);
        assert_eq!(ports.problem(HERE, port), None, "a free port needs no wait");
        fs::remove_dir_all(&dir).unwrap();
    }
}
