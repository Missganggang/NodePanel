//! Where the addresses in customers' links lead.
//!
//! With a domain in them, a server can move to another machine and every link and QR code stays
//! as it is, provided that the domain moves along. That part happens somewhere else, at whoever
//! manages the domain, and is easily forgotten or done halfway.

use super::{App, live::lock};
use anyhow::Result;
use rusqlite::{Connection, Row};
use serde::Serialize;
use std::{
    collections::{BTreeSet, HashMap},
    net::IpAddr,
    sync::Arc,
    time::Duration,
};
use sysinfo::Networks;
use tokio::{net::lookup_host, task::JoinSet};
use tracing::warn;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Place {
    /// To the server.
    Here,
    /// To the machine that was this server before.
    Previous,
    /// To Cloudflare's own network, which passes on websites but no proxies.
    Cloudflare,
    Elsewhere {
        ips: Vec<IpAddr>,
    },
    /// There is no such domain, or it has no address.
    Nowhere,
    /// Nobody answered the question.
    Unknown,
    /// The server has not joined yet, so nobody knows its address.
    Open {
        ips: Vec<IpAddr>,
    },
}

impl Place {
    /// Whether customers may still need the machine from before.
    pub fn keeps_previous(&self) -> bool {
        matches!(self, Self::Previous | Self::Unknown)
    }
}

/// What is known about a server's addresses.
#[derive(Debug, Clone, Default)]
struct Server {
    id: i64,
    /// What customers' links contain.
    address: String,
    joined: bool,
    ip: String,
    previous_ip: String,
}

/// Addresses that Cloudflare answers on, from https://www.cloudflare.com/ips/.
const CLOUDFLARE: &[&str] = &[
    "173.245.48.0/20",
    "103.21.244.0/22",
    "103.22.200.0/22",
    "103.31.4.0/22",
    "141.101.64.0/18",
    "108.162.192.0/18",
    "190.93.240.0/20",
    "188.114.96.0/20",
    "197.234.240.0/22",
    "198.41.128.0/17",
    "162.158.0.0/15",
    "104.16.0.0/13",
    "104.24.0.0/14",
    "172.64.0.0/13",
    "131.0.72.0/22",
    "2400:cb00::/32",
    "2606:4700::/32",
    "2803:f800::/32",
    "2405:b500::/32",
    "2405:8100::/32",
    "2a06:98c0::/29",
    "2c0f:f248::/32",
];

/// As a number that has the same length for both kinds, so ranges work the same way.
fn bits(ip: IpAddr) -> (bool, u128) {
    match ip {
        IpAddr::V4(ip) => (true, u128::from(u32::from(ip)) << 96),
        IpAddr::V6(ip) => (false, u128::from(ip)),
    }
}

fn is_cloudflare(ip: IpAddr) -> bool {
    CLOUDFLARE.iter().any(|range| {
        let (start, length) = range.split_once('/').expect("a range");
        let start = bits(start.parse().expect("an address"));
        let shift = 128 - length.parse::<u32>().expect("a length");
        let ip = bits(ip);
        ip.0 == start.0 && ip.1 >> shift == start.1 >> shift
    })
}

fn judge(server: &Server, found: &BTreeSet<IpAddr>, own: &BTreeSet<IpAddr>) -> Place {
    let is = |text: &str| text.parse().is_ok_and(|ip: IpAddr| found.contains(&ip));
    if found.is_empty() {
        return Place::Nowhere;
    }
    if found.iter().any(|ip| is_cloudflare(*ip)) {
        return Place::Cloudflare;
    }
    let ips = found.iter().copied().collect();
    if !server.joined {
        return Place::Open { ips };
    }
    // An agent without an address of its own sits next to the panel.
    if is(&server.ip) || server.ip.is_empty() && !found.is_disjoint(own) {
        return Place::Here;
    }
    if is(&server.previous_ip) {
        return Place::Previous;
    }
    Place::Elsewhere { ips }
}

/// The addresses behind a name, which may be none. Without an answer nobody knows.
pub async fn resolve(name: &str) -> Option<BTreeSet<IpAddr>> {
    if let Ok(ip) = name.parse() {
        return Some([ip].into());
    }
    let looking = tokio::time::timeout(Duration::from_secs(8), lookup_host((name, 443)));
    match looking.await.ok()? {
        Ok(found) => Some(found.map(|a| a.ip().to_canonical()).collect()),
        Err(e) => no_such_name(&e).then(BTreeSet::new),
    }
}

/// Whether an address is one of this machine's own.
pub fn is_ours(ip: IpAddr) -> bool {
    ip.is_loopback()
        || Networks::new_with_refreshed_list()
            .is_ok_and(|all| all.values().flat_map(|n| n.ip_networks()).any(|n| n.addr == ip))
}

/// Whether somebody comes from the panel's own machine. Many providers keep a server's public
/// address outside of it; then that the panel is found there has to do.
pub async fn is_beside_us(app: &App, ip: IpAddr) -> bool {
    is_ours(ip)
        || resolve(&app.settings().public_host).await.is_some_and(|found| found.contains(&ip))
}

/// Tells a name that does not exist from a name server that does not answer. The standard library
/// passes on only the words of the C library: the first two are those of musl, then glibc's.
fn no_such_name(error: &std::io::Error) -> bool {
    let text = error.to_string();
    let words = [
        "Name does not resolve",
        "Name has no usable address",
        "Name or service not known",
        "No address associated with hostname",
    ];
    words.iter().any(|w| text.contains(w))
        || cfg!(windows) && matches!(error.raw_os_error(), Some(11001 | 11004))
}

/// The servers with an address in their links, or just one of them.
fn servers(db: &Connection, id: Option<i64>) -> Result<Vec<Server>> {
    let mut q = db.prepare_cached(
        "SELECT id, address, secret_hash IS NOT NULL, detected_ip, prev_ip FROM nodes
         WHERE address <> '' AND id = coalesce(?1, id)",
    )?;
    let row = |r: &Row| {
        Ok(Server {
            id: r.get(0)?,
            address: r.get(1)?,
            joined: r.get(2)?,
            ip: r.get(3)?,
            previous_ip: r.get(4)?,
        })
    };
    Ok(q.query_map([id], row)?.collect::<rusqlite::Result<_>>()?)
}

async fn look(app: &App, servers: Vec<Server>) -> HashMap<i64, Place> {
    if servers.is_empty() {
        return HashMap::new();
    }
    let own = Arc::new(resolve(&app.settings().public_host).await.unwrap_or_default());
    *lock(&app.own_ip) = own.iter().find(|ip| !is_cloudflare(**ip)).copied();
    let mut looking = JoinSet::new();
    for server in servers {
        let own = own.clone();
        looking.spawn(async move {
            let found = resolve(&server.address).await;
            (server.id, found.map_or(Place::Unknown, |found| judge(&server, &found, &own)))
        });
    }
    looking.join_all().await.into_iter().collect()
}

/// Finds out where the address of every server leads.
pub async fn check(app: &App) -> Result<()> {
    let servers = app.db.call(|db| servers(db, None)).await?;
    let places = look(app, servers).await;
    *lock(&app.places) = places;
    Ok(())
}

/// The same for one server; none if it has no address of its own in its links.
pub async fn check_one(app: &App, id: i64) -> Result<Option<Place>> {
    let servers = app.db.call(move |db| servers(db, Some(id))).await?;
    let place = look(app, servers).await.remove(&id);
    match place.clone() {
        Some(place) => lock(&app.places).insert(id, place),
        None => lock(&app.places).remove(&id),
    };
    Ok(place)
}

/// The same without waiting for it, after something changed.
pub fn check_soon(app: &Arc<App>) {
    let app = app.clone();
    tokio::spawn(async move {
        if let Err(e) = check(&app).await {
            warn!("checking the servers' addresses failed: {e:#}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_machine_knows_its_own_addresses() {
        assert!(is_ours("127.0.0.1".parse().unwrap()));
        assert!(!is_ours("192.0.2.1".parse().unwrap()));
        // The one it would send from. This sends nothing yet.
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        if socket.connect("192.0.2.1:9").is_ok() {
            assert!(is_ours(socket.local_addr().unwrap().ip()));
        }
    }

    #[test]
    fn a_domain_leads_to_the_server_or_the_reason_is_told() {
        let set = |ips: &[&str]| ips.iter().map(|ip| ip.parse().unwrap()).collect::<BTreeSet<_>>();
        let server = Server {
            joined: true,
            ip: "203.0.113.5".into(),
            previous_ip: "198.51.100.7".into(),
            ..Default::default()
        };
        let of = |server: &Server, ips: &[&str]| judge(server, &set(ips), &set(&["192.0.2.1"]));
        assert_eq!(of(&server, &["203.0.113.5", "2001:db8::5"]), Place::Here);
        assert_eq!(of(&server, &["198.51.100.7"]), Place::Previous);
        assert!(Place::Previous.keeps_previous() && !Place::Here.keeps_previous());
        assert!(Place::Unknown.keeps_previous(), "no answer is no reason to stop it");
        assert_eq!(of(&server, &["104.21.3.4", "2606:4700:3030::1"]), Place::Cloudflare);
        assert_eq!(of(&server, &[]), Place::Nowhere);
        let ips = vec!["192.0.2.9".parse().unwrap()];
        assert_eq!(of(&server, &["192.0.2.9"]), Place::Elsewhere { ips: ips.clone() });

        let beside_the_panel = Server { joined: true, ..Default::default() };
        assert_eq!(of(&beside_the_panel, &["192.0.2.1"]), Place::Here);
        assert_eq!(of(&beside_the_panel, &["192.0.2.9"]), Place::Elsewhere { ips: ips.clone() });
        assert_eq!(of(&Server::default(), &["192.0.2.9"]), Place::Open { ips });
    }

    #[test]
    fn only_a_clear_answer_means_that_there_is_no_such_name() {
        let says = |text: &str| no_such_name(&std::io::Error::other(text.to_string()));
        let start = "failed to lookup address information:";
        assert!(says(&format!("{start} Name does not resolve")));
        assert!(says(&format!("{start} Name or service not known")));
        assert!(!says(&format!("{start} Try again")));
        assert!(!says(&format!("{start} Temporary failure in name resolution")));
    }

    #[test]
    fn cloudflare_is_recognised_by_its_ranges() {
        for (ip, wanted) in [
            ("104.16.0.0", true),
            ("104.27.255.255", true),
            ("104.28.0.1", false),
            ("104.15.255.255", false),
            ("2606:4700::6810:1", true),
            ("2606:4701::1", false),
        ] {
            assert_eq!(is_cloudflare(ip.parse().unwrap()), wanted, "{ip}");
        }
    }
}
