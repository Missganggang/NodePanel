//! Whether a listener can have its port.
//!
//! One whose port is taken opens by itself once the other program is gone. It must not get in the
//! way of a program that only restarts, though: whoever moves over from 3x-ui still has customers
//! there, and none of them could connect if its Xray came back and found the port gone.

use super::core::write_private;
use crate::shared::InboundSpec;
use std::{
    collections::BTreeMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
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
    taken: BTreeMap<Port, Instant>,
}

/// UDP or not, and the number. The same number can belong to two programs.
type Port = (bool, u16);

impl Ports {
    pub fn load(dir: &Path) -> Self {
        let file = dir.join(FILE);
        let ports: Vec<Port> = std::fs::read(&file)
            .ok()
            .and_then(|s| serde_json::from_slice(&s).ok())
            .unwrap_or_default();
        let now = Instant::now();
        Self { file, units: UNITS.into(), taken: ports.into_iter().map(|p| (p, now)).collect() }
    }

    /// Why a listener cannot have its port now, asked before Xray tries to open it.
    pub fn problem(&mut self, spec: &InboundSpec) -> Option<String> {
        let port = port_of(spec);
        let name = format!("{}port {}", if spec.is_udp() { "UDP " } else { "" }, spec.port);
        let in_use = format!("{name} is already used by another program on this server");
        match try_port(&spec.listen, port) {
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
                Some(format!("not allowed to open {name}"))
            }
            Err(e) => Some(format!("cannot open {name}: {e}")),
        }
    }

    /// Whether the port is with another program.
    pub fn is_taken(&self, spec: &InboundSpec) -> bool {
        self.taken.contains_key(&port_of(spec))
    }

    /// How long a port must have been free before it counts as given up. While 3x-ui is switched
    /// on, it may be getting an update, or this server has just booted.
    fn pause(&self) -> Duration {
        let link = self.units.join("multi-user.target.wants/x-ui.service");
        Duration::from_secs(if link.symlink_metadata().is_ok() { 120 } else { 3 })
    }

    fn save(&self) {
        let ports: Vec<Port> = self.taken.keys().copied().collect();
        if let Err(e) = write_private(&self.file, &ports) {
            warn!("cannot remember the ports of other programs: {e:#}");
        }
    }
}

fn port_of(spec: &InboundSpec) -> Port {
    (spec.is_udp(), spec.port)
}

/// Reserves the port for a moment without listening on it, which bothers nobody who opens it at
/// the same time.
fn try_port(listen: &str, (udp, port): Port) -> io::Result<()> {
    let ip = match listen {
        "" => IpAddr::from(Ipv4Addr::UNSPECIFIED),
        address => address.parse().map_err(io::Error::other)?,
    };
    if udp {
        return UdpSocket::bind((ip, port)).map(drop);
    }
    let socket = if ip.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }?;
    // Old connections on the port do not matter. On Windows this would allow taking it by force.
    #[cfg(unix)]
    socket.set_reuseaddr(true)?;
    socket.bind(SocketAddr::new(ip, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::Protocol;
    use std::{fs, net::TcpListener};

    const HERE: &str = "127.0.0.1";

    fn spec(port: u16, udp: bool) -> InboundSpec {
        let text = String::new;
        let protocol = if udp {
            Protocol::Hysteria {
                server_name: text(),
                certificate: text(),
                certificate_key: text(),
                obfs: text(),
            }
        } else {
            Protocol::Vless {
                dest: text(),
                server_names: vec![],
                private_key: text(),
                short_ids: vec![],
                flow: text(),
            }
        };
        InboundSpec { tag: "in-1".into(), listen: HERE.into(), port, users: vec![], protocol }
    }

    fn empty_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("np-ports-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    fn load(dir: &Path) -> Ports {
        Ports { units: dir.into(), ..Ports::load(dir) }
    }

    fn let_pass(ports: &mut Ports, spec: &InboundSpec, seconds: u64) {
        let seen = Instant::now().checked_sub(Duration::from_secs(seconds)).unwrap();
        ports.taken.insert(port_of(spec), seen);
    }

    fn other_program() -> (TcpListener, InboundSpec) {
        let listener = TcpListener::bind((HERE, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, spec(port, false))
    }

    #[tokio::test]
    async fn a_port_stays_with_3x_ui_until_that_is_switched_off() {
        let dir = empty_dir();
        let link = dir.join("multi-user.target.wants").join("x-ui.service");
        fs::create_dir(link.parent().unwrap()).unwrap();
        fs::write(&link, "").unwrap();

        let (other, spec) = other_program();
        let mut ports = load(&dir);
        assert!(ports.problem(&spec).unwrap().contains("already used by another program"));
        assert!(ports.is_taken(&spec));
        drop(other);
        let_pass(&mut ports, &spec, 60);
        assert!(ports.problem(&spec).is_some(), "it gets an update");
        let mut ports = load(&dir);
        assert!(ports.problem(&spec).is_some(), "the agent came up first after a reboot");

        fs::remove_file(&link).unwrap();
        let_pass(&mut ports, &spec, 4);
        assert_eq!(ports.problem(&spec), None);
        assert!(!ports.is_taken(&spec) && !load(&dir).is_taken(&spec));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn any_other_program_gets_a_moment_to_restart() {
        let dir = empty_dir();
        let (other, spec) = other_program();
        let mut ports = load(&dir);
        assert!(ports.problem(&spec).is_some());
        drop(other);
        assert!(ports.problem(&spec).is_some());
        let_pass(&mut ports, &spec, 4);
        assert_eq!(ports.problem(&spec), None);
        assert_eq!(ports.problem(&spec), None, "a free port needs no wait");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn udp_and_tcp_ports_of_the_same_number_have_nothing_to_do_with_each_other() {
        let dir = empty_dir();
        let mut ports = load(&dir);
        let (_other, tcp) = other_program();
        assert!(ports.problem(&tcp).unwrap().starts_with("port "));
        assert_eq!(ports.problem(&spec(tcp.port, true)), None);

        let other = UdpSocket::bind((HERE, 0)).unwrap();
        let udp = spec(other.local_addr().unwrap().port(), true);
        assert!(ports.problem(&udp).unwrap().starts_with("UDP port "));
        assert!(load(&dir).is_taken(&udp) && !ports.is_taken(&spec(udp.port, false)));
        fs::remove_dir_all(&dir).unwrap();
    }
}
