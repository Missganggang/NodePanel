//! Exit IPs: the pool of SOCKS5 servers that customers can leave through, so that sites see an
//! address of their own, and which of a customer's links leaves where.
//!
//! A customer may have several exits. Each one is a link of its own, told apart by a number inside
//! the customer's id. Links are never renumbered: what is behind one may change, the link does not.

pub mod checks;
pub mod parse;

use super::{
    db::is_duplicate,
    error::{ApiError, ApiResult, bad, not_found},
    nodes::valid_host,
};
use crate::shared::{EXTRA_ROUTES, ExitSpec, LineSpec, Way, route_of, with_route};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use uuid::Uuid;

/// The most links one customer can have.
const LAST_SLOT: i64 = (*EXTRA_ROUTES.end() - *EXTRA_ROUTES.start()) as i64;

/// How to reach a SOCKS5 server.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Socks {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
}

impl Socks {
    pub fn new(host: String, port: u16, (username, password): (&str, &str)) -> Self {
        Self { host, port, username: username.into(), password: password.into() }
    }

    pub fn check(&self) -> ApiResult<Self> {
        let clean = Self {
            host: self.host.trim().trim_matches(['[', ']']).to_lowercase(),
            username: self.username.trim().into(),
            password: self.password.trim().into(),
            ..self.clone()
        };
        if !valid_host(&clean.host) || clean.port == 0 {
            return Err(bad("exit_invalid", "Enter the address and port of a SOCKS5 server"));
        }
        if clean.username.is_empty() != clean.password.is_empty() {
            return Err(bad("exit_invalid", "Enter both a user name and a password, or neither"));
        }
        if clean.username.len() > 255 || clean.password.len() > 255 {
            return Err(bad("exit_invalid", "SOCKS5 has no room for a login this long"));
        }
        Ok(clean)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Exit {
    pub id: i64,
    /// What the admin calls it; empty for the name it has by itself.
    pub name: String,
    /// What customers read.
    pub title: String,
    #[serde(flatten)]
    pub socks: Socks,
    pub enabled: bool,
    pub expires_at: Option<i64>,
    pub note: String,
    /// The address sites see, and its country.
    pub ip: String,
    pub country: String,
    pub up: i64,
    pub down: i64,
    pub created_at: i64,
}

fn from_row(r: &Row) -> rusqlite::Result<Exit> {
    let (id, name) = (r.get("id")?, r.get::<_, String>("name")?);
    let (ip, country) = (r.get::<_, String>("ip")?, r.get::<_, String>("country")?);
    Ok(Exit {
        title: title(id, &name, &ip, &country),
        id,
        name,
        socks: Socks {
            host: r.get("host")?,
            port: r.get("port")?,
            username: r.get("username")?,
            password: r.get("password")?,
        },
        enabled: r.get("enabled")?,
        expires_at: r.get("expires_at")?,
        note: r.get("note")?,
        ip,
        country,
        up: r.get("up")?,
        down: r.get("down")?,
        created_at: r.get("created_at")?,
    })
}

/// Never the address of the SOCKS5 server: that is nobody's business but the admin's.
pub fn title(id: i64, name: &str, ip: &str, country: &str) -> String {
    if !name.is_empty() {
        return name.into();
    }
    if ip.is_empty() {
        return format!("Exit {id}");
    }
    match flag(country) {
        Some(flag) => format!("{flag} {ip}"),
        None => ip.into(),
    }
}

/// The two letters of a country as the symbols that show up as its flag.
fn flag(country: &str) -> Option<String> {
    let letters: Vec<u8> = country.bytes().filter(u8::is_ascii_uppercase).collect();
    if letters.len() != 2 || country.len() != 2 {
        return None;
    }
    letters.iter().map(|l| char::from_u32(0x1F1E6 + u32::from(l - b'A'))).collect()
}

pub fn list(db: &Connection) -> Result<Vec<Exit>> {
    let mut q = db.prepare_cached("SELECT * FROM exits ORDER BY id DESC")?;
    Ok(q.query_map([], from_row)?.collect::<rusqlite::Result<_>>()?)
}

pub fn get(db: &Connection, id: i64) -> ApiResult<Exit> {
    db.prepare_cached("SELECT * FROM exits WHERE id = ?1")?
        .query_row([id], from_row)
        .optional()?
        .ok_or_else(|| not_found("exit"))
}

/// The number of an exit that is in the pool already.
pub fn known(db: &Connection, socks: &Socks) -> Result<Option<i64>> {
    Ok(db
        .prepare_cached(
            "SELECT id FROM exits WHERE host = ?1 AND port = ?2 AND username = ?3 AND password = ?4",
        )?
        .query_row(params![socks.host, socks.port, socks.username, socks.password], |r| r.get(0))
        .optional()?)
}

/// Adds servers to the pool and returns their numbers in the same order. One that is there already
/// keeps its number and everything else.
pub fn add(
    db: &Connection,
    servers: &[(Socks, String)],
    expires_at: Option<i64>,
    note: &str,
    now: i64,
) -> ApiResult<Vec<i64>> {
    let mut insert = db.prepare_cached(
        "INSERT INTO exits (host, port, username, password, name, expires_at, note, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    let mut ids = vec![];
    for (socks, name) in servers {
        let s = socks.check()?;
        let id = match known(db, &s)? {
            Some(id) => id,
            None => insert.insert(params![
                s.host,
                s.port,
                s.username,
                s.password,
                name.trim(),
                expires_at,
                note.trim(),
                now
            ])?,
        };
        ids.push(id);
    }
    Ok(ids)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExitInput {
    pub name: String,
    pub server: Socks,
    pub enabled: bool,
    /// Until when it is rented. Only a reminder: it goes on working for as long as it does.
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub note: String,
}

pub fn update(db: &Connection, id: i64, input: &ExitInput) -> ApiResult<()> {
    let name = input.name.trim();
    if name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(bad("name_invalid", "Enter a name of up to 64 characters"));
    }
    set_server(db, id, &input.server)?;
    db.execute(
        "UPDATE exits SET name = ?2, enabled = ?3, expires_at = ?4, note = ?5 WHERE id = ?1",
        params![id, name, input.enabled, input.expires_at, input.note.trim()],
    )?;
    Ok(())
}

/// Puts another SOCKS5 server behind an exit. Customers keep their links and leave through the new
/// one within seconds.
fn set_server(db: &Connection, id: i64, socks: &Socks) -> ApiResult<()> {
    let s = socks.check()?;
    if get(db, id)?.socks == s {
        return Ok(());
    }
    db.execute(
        "UPDATE exits SET host = ?2, port = ?3, username = ?4, password = ?5, ip = '', country = '',
            alerted_at = NULL
         WHERE id = ?1",
        params![id, s.host, s.port, s.username, s.password],
    )
    .map_err(|e| {
        if is_duplicate(&e) {
            return bad("exit_known", "This SOCKS5 server is another exit in the pool already");
        }
        ApiError::from(e)
    })?;
    // What was found out about the one before says nothing about this one.
    db.execute("DELETE FROM exit_checks WHERE exit_id = ?1", [id])?;
    Ok(())
}

/// Puts new servers behind several exits, one by one in the given order. One that waits in the
/// pool for its first customer gives up its place there.
pub fn replace(
    db: &Connection,
    ids: &[i64],
    servers: &[(Socks, String)],
    expires_at: Option<i64>,
) -> ApiResult<()> {
    if ids.len() != servers.len() {
        return Err(bad(
            "exit_count",
            format!("{} exits need as many new servers, not {}", ids.len(), servers.len()),
        ));
    }
    for (id, (socks, name)) in ids.iter().zip(servers) {
        let socks = socks.check()?;
        if let Some(other) = known(db, &socks)?.filter(|other| other != id) {
            db.execute(
                "DELETE FROM exits WHERE id = ?1
                 AND NOT EXISTS (SELECT 1 FROM user_exits WHERE exit_id = ?1)",
                [other],
            )?;
        }
        set_server(db, *id, &socks)?;
        db.execute(
            "UPDATE exits SET expires_at = ?2, reminded_for = NULL,
                name = CASE ?3 WHEN '' THEN name ELSE ?3 END
             WHERE id = ?1",
            params![id, expires_at, name.trim()],
        )?;
    }
    Ok(())
}

/// Sends the customers of one exit through another. Their links stay the same.
pub fn move_customers(db: &Connection, from: i64, to: i64) -> ApiResult<usize> {
    get(db, to)?;
    Ok(db.execute("UPDATE user_exits SET exit_id = ?2 WHERE exit_id = ?1", params![from, to])?)
}

/// Deletes those that no customer has, and tells how many that were.
pub fn remove(db: &Connection, ids: &[i64]) -> Result<usize> {
    let mut delete = db.prepare_cached(
        "DELETE FROM exits WHERE id = ?1
         AND NOT EXISTS (SELECT 1 FROM user_exits WHERE exit_id = ?1)",
    )?;
    ids.iter().try_fold(0, |sum, id| Ok(sum + delete.execute([id])?))
}

/// One of a customer's links.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    /// Its number, which stays with it; none for a new one.
    pub slot: Option<i64>,
    /// None for a link that leaves from the server itself.
    pub exit_id: Option<i64>,
}

/// The first link is the customer's plain id. The others carry their number in it.
pub fn link_id(id: Uuid, slot: i64) -> Uuid {
    if slot == 1 { id } else { with_route(id, route(slot)) }
}

fn route(slot: i64) -> u16 {
    *EXTRA_ROUTES.start() + slot.clamp(0, LAST_SLOT) as u16
}

/// A random id. Random ids can hold a number that stands for one of the further links, which
/// would make two links the same.
pub fn new_uuid() -> Uuid {
    loop {
        let id = Uuid::new_v4();
        if !EXTRA_ROUTES.contains(&route_of(id)) {
            return id;
        }
    }
}

/// A customer's links in the order of their numbers; empty if there is only the first one, which
/// leaves from the server itself.
pub fn lines(db: &Connection, user_id: i64) -> Result<Vec<Line>> {
    let mut q =
        db.prepare_cached("SELECT slot, exit_id FROM user_exits WHERE user_id = ?1 ORDER BY slot")?;
    let row = |r: &Row| Ok(Line { slot: Some(r.get(0)?), exit_id: r.get(1)? });
    Ok(q.query_map([user_id], row)?.collect::<rusqlite::Result<_>>()?)
}

/// A link a customer can use: its number, and the exit behind it with what that is called.
pub struct OpenLink {
    pub slot: i64,
    pub exit: Option<(i64, String)>,
}

/// The links a customer can use. Exits of the same name are told apart by the number of the link.
/// An exit that is switched off takes its links along.
pub fn open_links(db: &Connection, user_id: i64) -> Result<Vec<OpenLink>> {
    let lines = lines(db, user_id)?;
    if lines.is_empty() {
        return Ok(vec![OpenLink { slot: 1, exit: None }]);
    }
    let mut links = vec![];
    let mut titles = BTreeSet::new();
    for Line { slot, exit_id } in lines {
        let slot = slot.unwrap_or(1);
        let exit = exit_id.map(|id| get(db, id)).transpose()?;
        if exit.as_ref().is_some_and(|e| !e.enabled) {
            continue;
        }
        let exit = exit.map(|e| match titles.insert(e.title.clone()) {
            true => (e.id, e.title),
            false => (e.id, format!("{} #{slot}", e.title)),
        });
        links.push(OpenLink { slot, exit });
    }
    Ok(links)
}

/// Decides where a customer's links leave. New ones get numbers nobody has seen before, so a link
/// that was taken away does not come back to life with another exit behind it.
pub fn set_lines(db: &Connection, user_id: i64, wanted: &[Line]) -> ApiResult<()> {
    let (id, mut last): (String, i64) = db
        .query_row("SELECT uuid, last_slot FROM users WHERE id = ?1", [user_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?
        .ok_or_else(|| not_found("customer"))?;
    let own = route_of(id.parse().context("unreadable id")?);
    let free = |slot: i64, taken: &BTreeSet<i64>| !taken.contains(&slot) && route(slot) != own;

    let mut taken = BTreeSet::new();
    for slot in wanted.iter().filter_map(|l| l.slot) {
        if !(1..=LAST_SLOT).contains(&slot) || !taken.insert(slot) {
            return Err(bad("value_invalid", "Two links have the same number"));
        }
        if slot != 1 && route(slot) == own {
            return Err(bad(
                "uuid_taken",
                "This UUID already stands for another link of this customer",
            ));
        }
    }
    let mut lines = vec![];
    for line in wanted {
        let slot = match line.slot {
            Some(slot) => slot,
            // Someone who never had an exit gets it behind the link they know.
            None if last == 1 && !taken.contains(&1) => 1,
            None => (last + 1..=LAST_SLOT)
                .find(|s| free(*s, &taken))
                .or_else(|| (2..=LAST_SLOT).find(|s| free(*s, &taken)))
                .ok_or_else(|| {
                    bad("value_invalid", format!("A customer can have up to {LAST_SLOT} links"))
                })?,
        };
        taken.insert(slot);
        last = last.max(slot);
        lines.push((slot, line.exit_id));
    }

    db.execute("DELETE FROM user_exits WHERE user_id = ?1", [user_id])?;
    db.execute("UPDATE users SET last_slot = ?2 WHERE id = ?1", params![user_id, last])?;
    if matches!(lines[..], [] | [(1, None)]) {
        return Ok(());
    }
    let mut insert =
        db.prepare_cached("INSERT INTO user_exits (user_id, slot, exit_id) VALUES (?1, ?2, ?3)")?;
    for (slot, exit) in lines {
        if let Some(exit) = exit {
            get(db, exit)?;
        }
        insert.execute(params![user_id, slot, exit])?;
    }
    Ok(())
}

/// Gives a customer one more exit. If they had none so far, it goes behind the link they know:
/// what was handed out to them stays as it is and leaves from another address from now on.
pub fn give(db: &Connection, user_id: i64, exit_id: i64) -> ApiResult<()> {
    let mut wanted = lines(db, user_id)?;
    if wanted.iter().any(|l| l.exit_id == Some(exit_id)) {
        return Ok(());
    }
    let slot = wanted.is_empty().then_some(1);
    wanted.push(Line { slot, exit_id: Some(exit_id) });
    set_lines(db, user_id, &wanted)
}

/// Where the links of these customers lead on a server, and the exits that takes.
///
/// Whoever never had an exit is not mentioned. For all others every link that is not listed is
/// closed, so none leaves from the server's own address by mistake.
pub fn on_node(
    db: &Connection,
    node_id: i64,
    users: &HashSet<i64>,
) -> Result<(Vec<ExitSpec>, Vec<LineSpec>)> {
    let mut q = db.prepare_cached(
        "SELECT u.id, u.uuid, x.slot, x.exit_id, e.enabled
         FROM users u LEFT JOIN user_exits x ON x.user_id = u.id LEFT JOIN exits e ON e.id = x.exit_id
         WHERE x.slot IS NOT NULL OR u.last_slot > 1
         ORDER BY u.id, x.slot",
    )?;
    let mut lines = vec![];
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let user: i64 = r.get(0)?;
        if !users.contains(&user) {
            continue;
        }
        let slot = r.get::<_, Option<i64>>(2)?.unwrap_or(1);
        let id: Uuid = r.get::<_, String>(1)?.parse().context("unreadable id")?;
        let way = match (r.get::<_, Option<i64>>(3)?, r.get::<_, Option<bool>>(4)?) {
            (None, _) => Way::Node,
            (Some(exit), Some(true)) => Way::Exit(exit),
            (Some(_), _) => Way::Closed,
        };
        let key = super::desired::user_key(user);
        lines.push(LineSpec { key, route: route_of(link_id(id, slot)), way });
    }
    let used = lines.iter().filter_map(|l| match l.way {
        Way::Exit(id) => Some(id),
        _ => None,
    });
    let exits = used.collect::<BTreeSet<_>>().into_iter().map(|id| spec(db, node_id, id));
    Ok((exits.collect::<Result<_>>()?, lines))
}

/// An exit as a server needs to know it.
pub fn spec(db: &Connection, node_id: i64, id: i64) -> Result<ExitSpec> {
    // Until this server has looked for itself, what the others found out is the best guess.
    let mut q = db.prepare_cached(
        "SELECT host, port, username, password, COALESCE(
            (SELECT udp FROM exit_checks WHERE exit_id = e.id AND node_id = ?2 AND completed_at IS NOT NULL),
            (SELECT MAX(udp) FROM exit_checks WHERE exit_id = e.id), 0)
         FROM exits e WHERE id = ?1",
    )?;
    Ok(q.query_row([id, node_id], |r| {
        Ok(ExitSpec {
            id,
            host: r.get(0)?,
            port: r.get(1)?,
            username: r.get(2)?,
            password: r.get(3)?,
            udp: r.get(4)?,
        })
    })?)
}

/// The customers of each exit, by name.
pub fn customers(db: &Connection) -> Result<HashMap<i64, Vec<(i64, String)>>> {
    let mut q = db.prepare_cached(
        "SELECT DISTINCT x.exit_id, u.id, u.name FROM user_exits x JOIN users u ON u.id = x.user_id
         WHERE x.exit_id IS NOT NULL ORDER BY u.id",
    )?;
    let mut map: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        map.entry(r.get(0)?).or_default().push((r.get(1)?, r.get(2)?));
    }
    Ok(map)
}

/// The other way round: the names of each customer's exits, in the order of the links.
pub fn of_customers(db: &Connection) -> Result<HashMap<i64, Vec<String>>> {
    let titles: HashMap<i64, String> = list(db)?.into_iter().map(|e| (e.id, e.title)).collect();
    let mut q = db.prepare_cached(
        "SELECT user_id, exit_id FROM user_exits WHERE exit_id IS NOT NULL ORDER BY user_id, slot",
    )?;
    let mut map: HashMap<i64, Vec<String>> = HashMap::new();
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let title = titles.get(&r.get(1)?).cloned().unwrap_or_default();
        map.entry(r.get(0)?).or_default().push(title);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::{
        customers::{self, CustomerInput},
        db::in_memory,
    };
    use chrono::FixedOffset;

    fn socks(host: &str) -> (Socks, String) {
        (Socks::new(host.into(), 1080, ("user", "pass")), String::new())
    }

    fn customer(db: &Connection, name: &str, exits: &[Option<i64>]) -> i64 {
        let lines = exits.iter().map(|e| Line { slot: None, exit_id: *e }).collect();
        let input = CustomerInput { name: name.into(), lines: Some(lines), ..Default::default() };
        customers::create(db, &input, 0, FixedOffset::east_opt(0).unwrap()).unwrap()
    }

    /// A node, three exits.
    fn setup() -> (Connection, Vec<i64>) {
        let db = in_memory();
        db.execute("INSERT INTO nodes (id, name, created_at) VALUES (1, 'A', 0)", []).unwrap();
        let servers = ["192.0.2.1", "192.0.2.2", "192.0.2.3"].map(socks);
        let ids = add(&db, &servers, None, "", 0).unwrap();
        (db, ids)
    }

    #[test]
    fn a_link_keeps_its_number_and_a_number_is_never_given_out_twice() {
        let (db, e) = setup();
        let anna = customer(&db, "anna", &[Some(e[0]), Some(e[1])]);
        let now = || -> Vec<(i64, Option<i64>)> {
            lines(&db, anna).unwrap().iter().map(|l| (l.slot.unwrap(), l.exit_id)).collect()
        };
        assert_eq!(now(), [(1, Some(e[0])), (2, Some(e[1]))]);
        let line = |slot, exit| Line { slot, exit_id: Some(exit) };
        // Link 2 goes, a new one comes, link 1 gets another exit.
        set_lines(&db, anna, &[line(Some(1), e[2]), line(None, e[1])]).unwrap();
        assert_eq!(now(), [(1, Some(e[2])), (3, Some(e[1]))]);
        let twice = [line(Some(3), e[0]), line(Some(3), e[1])];
        assert_eq!(set_lines(&db, anna, &twice).unwrap_err().code, "value_invalid");
        assert_eq!(set_lines(&db, anna, &[line(None, 99)]).unwrap_err().code, "not_found");

        // Back to a single link without an exit. Numbers 2 and 3 must not lead anywhere now.
        set_lines(&db, anna, &[Line { slot: Some(1), exit_id: None }]).unwrap();
        assert!(now().is_empty());
        let (exits, ways) = on_node(&db, 1, &[anna].into()).unwrap();
        assert!(exits.is_empty() && ways.len() == 1 && ways[0].way == Way::Node);
        // Someone who never had an exit is not worth a word.
        let ben = customer(&db, "ben", &[None]);
        assert!(on_node(&db, 1, &[ben].into()).unwrap().1.is_empty());
    }

    #[test]
    fn a_customer_who_is_given_an_exit_keeps_the_link_they_know() {
        let (db, e) = setup();
        let anna = customer(&db, "anna", &[]);
        let now = || -> Vec<(i64, Option<i64>)> {
            lines(&db, anna).unwrap().iter().map(|l| (l.slot.unwrap(), l.exit_id)).collect()
        };
        give(&db, anna, e[0]).unwrap();
        assert_eq!(now(), [(1, Some(e[0]))]);
        give(&db, anna, e[1]).unwrap();
        give(&db, anna, e[1]).unwrap();
        assert_eq!(now(), [(1, Some(e[0])), (2, Some(e[1]))]);
        // Also after they had several and gave them all back.
        set_lines(&db, anna, &[Line { slot: Some(1), exit_id: None }]).unwrap();
        give(&db, anna, e[2]).unwrap();
        assert_eq!(now(), [(1, Some(e[2]))]);
        assert_eq!(give(&db, anna, 99).unwrap_err().code, "not_found");
        assert_eq!(give(&db, 99, e[0]).unwrap_err().code, "not_found");
    }

    #[test]
    fn a_link_never_gets_the_number_that_the_id_has_by_itself() {
        let (db, e) = setup();
        let anna = customer(&db, "anna", &[Some(e[0]), Some(e[1]), Some(e[2])]);
        let own = with_route(Uuid::new_v4(), route(3)).to_string();
        let set = || db.execute("UPDATE users SET uuid = ?1", [&own]).unwrap();
        set();
        let all = lines(&db, anna).unwrap();
        assert_eq!(set_lines(&db, anna, &all).unwrap_err().code, "uuid_taken");
        let ben = customer(&db, "ben", &[None]);
        db.execute("DELETE FROM users WHERE id = ?1", [anna]).unwrap();
        set();
        let new = [None, Some(e[0]), Some(e[1])].map(|exit_id| Line { slot: None, exit_id });
        set_lines(&db, ben, &new).unwrap();
        let slots: Vec<_> = lines(&db, ben).unwrap().iter().filter_map(|l| l.slot).collect();
        assert_eq!(slots, [1, 2, 4]);
    }

    #[test]
    fn servers_hear_about_the_links_of_their_customers_and_the_exits_these_need() {
        let (db, e) = setup();
        let anna = customer(&db, "anna", &[Some(e[0]), None, Some(e[1])]);
        let ben = customer(&db, "ben", &[Some(e[0])]);
        customer(&db, "carl", &[Some(e[2])]);
        db.execute("UPDATE exits SET enabled = 0 WHERE id = ?1", [e[1]]).unwrap();
        let (exits, ways) = on_node(&db, 1, &[anna, ben].into()).unwrap();
        assert_eq!(exits.iter().map(|x| x.id).collect::<Vec<_>>(), [e[0]]);
        let ways: Vec<_> = ways.iter().map(|w| (w.key.clone(), w.way.clone())).collect();
        let (a, b) = (format!("u{anna}"), format!("u{ben}"));
        let wanted = [
            (a.clone(), Way::Exit(e[0])),
            (a.clone(), Way::Node),
            (a, Way::Closed),
            (b, Way::Exit(e[0])),
        ];
        assert_eq!(ways, wanted);
        // The link with the exit that is switched off is not offered to the customer either.
        assert_eq!(open_links(&db, anna).unwrap().len(), 2);
    }

    #[test]
    fn exits_are_exchanged_without_touching_links_and_only_unused_ones_go() {
        let (db, e) = setup();
        let anna = customer(&db, "anna", &[Some(e[0])]);
        db.execute("UPDATE exits SET ip = '203.0.113.9', country = 'JP'", []).unwrap();
        assert_eq!(get(&db, e[0]).unwrap().title, "🇯🇵 203.0.113.9");

        // The new server waits in the pool already; it gives up its place there.
        replace(&db, &[e[0]], &[(socks("192.0.2.2").0, "Tokyo".into())], Some(500)).unwrap();
        let now = get(&db, e[0]).unwrap();
        assert_eq!((now.socks.host.as_str(), now.title.as_str()), ("192.0.2.2", "Tokyo"));
        assert_eq!((now.ip.as_str(), now.expires_at), ("", Some(500)));
        assert_eq!(get(&db, e[1]).unwrap_err().code, "not_found");
        assert_eq!(lines(&db, anna).unwrap()[0].exit_id, Some(e[0]));
        let two = [socks("192.0.2.8"), socks("192.0.2.9")];
        assert_eq!(replace(&db, &[e[0]], &two, None).unwrap_err().code, "exit_count");
        // One that others depend on is not taken away from them.
        customer(&db, "ben", &[Some(e[2])]);
        let taken = replace(&db, &[e[0]], &[socks("192.0.2.3")], None);
        assert_eq!(taken.unwrap_err().code, "exit_known");

        assert_eq!(move_customers(&db, e[0], e[2]).unwrap(), 1);
        assert_eq!(remove(&db, &e).unwrap(), 1);
        assert_eq!(list(&db).unwrap().len(), 1);
        assert_eq!(customers(&db).unwrap()[&e[2]].len(), 2);
        assert_eq!(of_customers(&db).unwrap()[&anna], [get(&db, e[2]).unwrap().title]);
        // Adding a known one again changes nothing.
        assert_eq!(add(&db, &[socks("192.0.2.3")], None, "x", 9).unwrap(), [e[2]]);
    }

    #[test]
    fn names_say_what_customers_get_and_never_where_it_comes_from() {
        assert_eq!(title(7, "", "", ""), "Exit 7");
        assert_eq!(title(7, "", "203.0.113.9", ""), "203.0.113.9");
        assert_eq!(title(7, "", "203.0.113.9", "US"), "🇺🇸 203.0.113.9");
        assert_eq!(title(7, "Home", "203.0.113.9", "US"), "Home");
        for broken in
            [("", 1, "", ""), ("a b", 1, "", ""), ("1.2.3.4", 0, "", ""), ("1.2.3.4", 1, "u", "")]
        {
            let (host, port, user, password) = broken;
            Socks::new(host.into(), port, (user, password)).check().unwrap_err();
        }
    }
}
