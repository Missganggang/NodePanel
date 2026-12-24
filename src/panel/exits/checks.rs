//! Whether exits work: which server looks at which one, and when, and what the admins get to hear.
//!
//! Only a server can tell: a SOCKS5 server may let in one address and refuse another. So each exit
//! is looked at by the servers whose customers leave through it, every few minutes. That is just
//! a login. Once a day, and whenever something may have changed, the server also asks through the
//! exit which address sites see.

use super::{Exit, spec, title};
use crate::{
    panel::{
        App,
        customers::{HAS_ACCESS, MAY_CONNECT},
        live::lock,
        nodes::OFFLINE_AFTER,
    },
    shared::{Action, ExitCheck, ExitSpec},
    util::now,
};
use anyhow::Result;
use rusqlite::{Connection, named_params, params};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};
use tracing::debug;

const DAY: i64 = 86400;
/// How often an exit with customers is looked at.
const PAUSE: i64 = 290;
/// The same after a first failure, which may be nothing.
const RETRY: i64 = 50;
/// So many failures in a row are no accident.
const FAILURES: i64 = 2;
/// A server gets this many at a time, and this long to answer.
const PORTION: usize = 100;
const PATIENCE: Duration = Duration::from_secs(120);

/// What one server is to look at.
#[derive(Debug, PartialEq)]
pub struct Job {
    pub node_id: i64,
    pub exits: Vec<ExitSpec>,
    pub complete: bool,
}

/// What a server found out the last time.
#[derive(Debug, Clone, Serialize)]
pub struct Found {
    pub node_id: i64,
    pub node: String,
    pub checked_at: i64,
    pub error: Option<String>,
    pub latency_ms: i64,
    /// None if nobody has looked yet.
    pub udp: Option<bool>,
    #[serde(skip)]
    pub failures: i64,
}

/// Which servers have customers that leave through an exit.
pub fn in_use(db: &Connection, now: i64) -> Result<HashMap<i64, BTreeSet<i64>>> {
    let mut q = db.prepare_cached(&format!(
        "SELECT DISTINCT x.exit_id, i.node_id
         FROM user_exits x JOIN exits e ON e.id = x.exit_id AND e.enabled = 1
            JOIN users u ON u.id = x.user_id JOIN inbounds i ON i.enabled = 1
         WHERE {MAY_CONNECT} AND {HAS_ACCESS}"
    ))?;
    let mut map: HashMap<i64, BTreeSet<i64>> = HashMap::new();
    let mut rows = q.query(named_params! { ":now": now })?;
    while let Some(r) = rows.next()? {
        map.entry(r.get(0)?).or_default().insert(r.get(1)?);
    }
    Ok(map)
}

/// The latest results for every exit. Old ones come from servers that have no reason to look any
/// more, and say nothing.
pub fn latest(db: &Connection, now: i64) -> Result<HashMap<i64, Vec<Found>>> {
    let mut q = db.prepare_cached(
        "SELECT c.exit_id, c.node_id, n.name, c.checked_at, c.error, c.latency_ms, c.failures,
            CASE WHEN c.completed_at IS NULL THEN NULL ELSE c.udp END
         FROM exit_checks c JOIN nodes n ON n.id = c.node_id WHERE c.checked_at > ?1
         ORDER BY n.sort, n.id",
    )?;
    let mut map: HashMap<i64, Vec<Found>> = HashMap::new();
    let mut rows = q.query([now - 2 * DAY])?;
    while let Some(r) = rows.next()? {
        map.entry(r.get(0)?).or_default().push(Found {
            node_id: r.get(1)?,
            node: r.get(2)?,
            checked_at: r.get(3)?,
            error: r.get(4)?,
            latency_ms: r.get(5)?,
            failures: r.get(6)?,
            udp: r.get(7)?,
        });
    }
    Ok(map)
}

/// The state of an exit in one word.
pub fn state(exit: &Exit, found: &[Found]) -> &'static str {
    let broken = found.iter().filter(|f| f.error.is_some()).count();
    match (exit.enabled, broken) {
        (false, _) => "off",
        _ if found.is_empty() => "unchecked",
        (_, 0) => "works",
        (_, n) if n == found.len() => "broken",
        // Some servers get through, others do not.
        _ => "partly",
    }
}

/// When a server looked at an exit, and how that went.
#[derive(Clone, Copy, Default)]
struct Last {
    checked: i64,
    completed: Option<i64>,
    failures: i64,
}

/// What is due now, given the servers that can look.
pub fn due(db: &Connection, nodes: &[i64], now: i64) -> Result<Vec<Job>> {
    let in_use = in_use(db, now)?;
    let mut q = db.prepare_cached(
        "SELECT e.id, c.node_id, c.checked_at, c.completed_at, c.failures
         FROM exits e LEFT JOIN exit_checks c ON c.exit_id = e.id WHERE e.enabled = 1 ORDER BY e.id",
    )?;
    let mut exits: BTreeMap<i64, HashMap<i64, Last>> = BTreeMap::new();
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let checks = exits.entry(r.get(0)?).or_default();
        if let Some(node) = r.get(1)? {
            let last = Last { checked: r.get(2)?, completed: r.get(3)?, failures: r.get(4)? };
            checks.insert(node, last);
        }
    }

    let mut wanted: BTreeMap<(i64, bool), Vec<i64>> = BTreeMap::new();
    let nobody = BTreeSet::new();
    for (id, checks) in exits {
        let users = in_use.get(&id).unwrap_or(&nobody);
        let serving: Vec<i64> = nodes.iter().copied().filter(|n| users.contains(n)).collect();
        for node in &serving {
            let Last { checked, completed, failures } =
                checks.get(node).copied().unwrap_or_default();
            let pause = if failures == 1 { RETRY } else { PAUSE };
            // After a failure the server behind it may be another one.
            let complete = failures > 0 || completed.is_none_or(|at| now - at >= DAY);
            if now - checked >= pause {
                wanted.entry((*node, complete)).or_default().push(id);
            }
        }
        let last = checks.values().map(|c| c.checked).max().unwrap_or(0);
        if serving.is_empty() && !nodes.is_empty() && now - last >= DAY {
            let node = nodes[id.unsigned_abs() as usize % nodes.len()];
            wanted.entry((node, true)).or_default().push(id);
        }
    }
    jobs(db, wanted)
}

/// A complete look at certain exits right now: from every server that uses them, or else from any.
pub fn all_of(db: &Connection, ids: &[i64], nodes: &[i64], now: i64) -> Result<Vec<Job>> {
    let in_use = in_use(db, now)?;
    let nobody = BTreeSet::new();
    let mut wanted: BTreeMap<(i64, bool), Vec<i64>> = BTreeMap::new();
    for (i, id) in ids.iter().enumerate() {
        let users = in_use.get(id).unwrap_or(&nobody);
        let mut serving: Vec<i64> = nodes.iter().copied().filter(|n| users.contains(n)).collect();
        if serving.is_empty() && !nodes.is_empty() {
            serving.push(nodes[i % nodes.len()]);
        }
        for node in serving {
            wanted.entry((node, true)).or_default().push(*id);
        }
    }
    jobs(db, wanted)
}

fn jobs(db: &Connection, wanted: BTreeMap<(i64, bool), Vec<i64>>) -> Result<Vec<Job>> {
    let job = |((node_id, complete), ids): ((i64, bool), Vec<i64>)| {
        let exits = ids.into_iter().map(|id| spec(db, node_id, id)).collect::<Result<_>>()?;
        Ok(Job { node_id, exits, complete })
    };
    wanted.into_iter().map(job).collect()
}

/// Writes down what a server found out, except about exits that have changed since it was asked.
pub fn record(
    db: &Connection,
    node_id: i64,
    asked: &[ExitSpec],
    found: &[ExitCheck],
    now: i64,
) -> Result<()> {
    let mut save = db.prepare_cached(
        "INSERT INTO exit_checks (exit_id, node_id, checked_at, completed_at, failures, error, latency_ms, udp)
         SELECT e.id, n.id, :now, :completed, :error IS NOT NULL, :error, :latency, :udp
         FROM exits e, nodes n
         WHERE e.id = :id AND n.id = :node AND e.host = :host AND e.port = :port
            AND e.username = :username AND e.password = :password
         ON CONFLICT (exit_id, node_id) DO UPDATE SET
            checked_at = excluded.checked_at,
            completed_at = COALESCE(excluded.completed_at, completed_at),
            failures = CASE WHEN excluded.error IS NULL THEN 0 ELSE failures + 1 END,
            latency_ms = CASE WHEN excluded.error IS NULL THEN excluded.latency_ms ELSE latency_ms END,
            udp = CASE WHEN excluded.completed_at IS NULL THEN udp ELSE excluded.udp END,
            error = excluded.error",
    )?;
    let mut name =
        db.prepare_cached("UPDATE exits SET ip = ?2, country = ?3 WHERE id = ?1 AND ?2 <> ''")?;
    for check in found {
        let Some(e) = asked.iter().find(|e| e.id == check.id) else { continue };
        let seen = check.seen.as_ref().filter(|_| check.error.is_none());
        let saved = save.execute(named_params! {
            ":id": e.id, ":node": node_id, ":now": now,
            ":host": e.host, ":port": e.port, ":username": e.username, ":password": e.password,
            ":completed": seen.map(|_| now),
            ":error": check.error,
            ":latency": check.latency_ms.min(60_000) as i64,
            ":udp": seen.is_some_and(|s| s.udp),
        })?;
        if let Some(seen) = seen.filter(|_| saved > 0) {
            name.execute(params![e.id, seen.ip, seen.country])?;
        }
    }
    Ok(())
}

/// An exit that stopped working for customers.
#[derive(Debug, PartialEq)]
pub struct Trouble {
    pub title: String,
    pub error: String,
    pub nodes: Vec<String>,
    /// Who leaves through it.
    pub customers: Vec<String>,
}

/// What changed since the admins heard about it the last time.
#[derive(Debug, Default, PartialEq)]
pub struct News {
    pub broken: Vec<Trouble>,
    pub works_again: Vec<String>,
}

pub fn news(db: &mut Connection, now: i64) -> Result<News> {
    let (in_use, latest) = (in_use(db, now)?, latest(db, now)?);
    let mut customers = super::customers(db)?;
    let exits: Vec<(i64, String, Option<i64>)> = db
        .prepare_cached("SELECT id, name, ip, country, alerted_at FROM exits ORDER BY id")?
        .query_map([], |r| {
            let (id, name, ip, country): (_, String, String, String) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            Ok((id, title(id, &name, &ip, &country), r.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut news = News::default();
    let tx = db.transaction()?;
    let set = |id: i64, at: Option<i64>| {
        tx.execute("UPDATE exits SET alerted_at = ?2 WHERE id = ?1", params![id, at])
    };
    for (id, title, alerted_at) in exits {
        let Some(nodes) = in_use.get(&id) else {
            if alerted_at.is_some() {
                set(id, None)?;
            }
            continue;
        };
        let fresh = |f: &&Found| nodes.contains(&f.node_id) && now - f.checked_at < 3 * PAUSE;
        let found: Vec<&Found> = latest.get(&id).into_iter().flatten().filter(fresh).collect();
        let broken: Vec<&&Found> = found.iter().filter(|f| f.failures >= FAILURES).collect();
        if !broken.is_empty() && alerted_at.is_none() {
            set(id, Some(now))?;
            news.broken.push(Trouble {
                title,
                error: broken[0].error.clone().unwrap_or_default(),
                nodes: broken.iter().map(|f| f.node.clone()).collect(),
                customers: customers
                    .remove(&id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(_, name)| name)
                    .collect(),
            });
        } else if alerted_at.is_some() && !found.is_empty() && found.iter().all(|f| f.failures == 0)
        {
            set(id, None)?;
            news.works_again.push(title);
        }
    }
    tx.commit()?;
    Ok(news)
}

/// Exits whose rental ends within some days, each once for every end date.
pub fn ending(db: &Connection, now: i64, days: i64) -> Result<Vec<(String, i64, i64)>> {
    let mut q = db.prepare_cached(
        "UPDATE exits SET reminded_for = expires_at
         WHERE enabled = 1 AND expires_at BETWEEN ?1 AND ?2 AND reminded_for IS NOT expires_at
         RETURNING id, name, ip, country, expires_at,
            (SELECT COUNT(DISTINCT user_id) FROM user_exits WHERE exit_id = exits.id)",
    )?;
    let mut list: Vec<(String, i64, i64)> = q
        .query_map([now - DAY, now + days * DAY], |r| {
            let (name, ip, country): (String, String, String) = (r.get(1)?, r.get(2)?, r.get(3)?);
            Ok((title(r.get(0)?, &name, &ip, &country), r.get(4)?, r.get(5)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    list.sort_by_key(|(_, at, _)| *at);
    Ok(list)
}

/// The connected servers whose agents know how to look at an exit.
pub async fn able(app: &App) -> Result<Vec<i64>> {
    let mut nodes: Vec<i64> = app
        .db
        .call(|db| {
            let mut q = db.prepare_cached(
                "SELECT id FROM nodes WHERE enabled = 1 AND secret_hash IS NOT NULL AND seen_at > ?1
                 ORDER BY sort, id",
            )?;
            Ok(q.query_map([now() - OFFLINE_AFTER], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await?;
    nodes.retain(|id| app.live.is_current(*id));
    Ok(nodes)
}

/// Lets servers look at exits, without making anyone wait for it.
pub fn start(app: &Arc<App>, jobs: Vec<Job>) {
    let mut checking = lock(&app.live.checking);
    for exit in jobs.iter().flat_map(|j| &j.exits) {
        *checking.entry(exit.id).or_default() += 1;
    }
    for job in jobs {
        tokio::spawn(run(app.clone(), job));
    }
}

async fn run(app: Arc<App>, job: Job) {
    // One portion after the other: hundreds of dead servers at once would take too long.
    for portion in job.exits.chunks(PORTION) {
        if let Err(e) = look(&app, job.node_id, portion, job.complete).await {
            debug!("checking exits did not work out: {e:#}");
        }
        let mut checking = lock(&app.live.checking);
        for exit in portion {
            if let Some(n) = checking.get_mut(&exit.id) {
                *n -= 1;
            }
        }
        checking.retain(|_, n| *n > 0);
    }
}

async fn look(app: &Arc<App>, node_id: i64, exits: &[ExitSpec], complete: bool) -> Result<()> {
    let action = Action::CheckExits { exits: exits.to_vec(), complete };
    let answer = app
        .command(node_id, action, PATIENCE)
        .await
        .map_err(|e| anyhow::anyhow!("{}: {}", e.code, e.message))?;
    let found: Vec<ExitCheck> = serde_json::from_value(answer)?;
    let asked = exits.to_vec();
    app.db.call(move |db| record(db, node_id, &asked, &found, now())).await?;
    if complete {
        // Whether an exit forwards UDP decides how servers use it.
        app.changed();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        panel::{
            customers::{self, CustomerInput},
            db::in_memory,
            exits::{self, Line, Socks},
            inbounds::{self, InboundInput},
        },
        shared::ExitSeen,
    };
    use chrono::FixedOffset;

    const HOUR: i64 = 3600;

    /// Two servers and two exits. Anna leaves through the first exit and may use the first server.
    fn setup() -> (Connection, [i64; 2]) {
        let db = in_memory();
        db.execute_batch(
            "INSERT INTO nodes (id, name, created_at) VALUES (1, 'Tokyo', 0), (2, 'Paris', 0);",
        )
        .unwrap();
        let servers =
            [1, 2].map(|port| (Socks::new("192.0.2.1".into(), port, ("u", "p")), String::new()));
        let ids = exits::add(&db, &servers, None, "", 0).unwrap();
        let [first, _] = [1, 2].map(|node_id| {
            inbounds::save(&db, None, &InboundInput { node_id, ..Default::default() }, 0).unwrap()
        });
        let anna = CustomerInput {
            name: "anna".into(),
            access: Some("custom".into()),
            inbound_ids: vec![first],
            lines: Some(vec![Line { slot: None, exit_id: Some(ids[0]) }]),
            ..Default::default()
        };
        customers::create(&db, &anna, 0, FixedOffset::east_opt(0).unwrap()).unwrap();
        (db, [ids[0], ids[1]])
    }

    fn found(id: i64, error: Option<&str>, udp: Option<bool>) -> ExitCheck {
        ExitCheck {
            id,
            error: error.map(String::from),
            latency_ms: 80,
            seen: udp.map(|udp| ExitSeen { ip: "203.0.113.9".into(), country: "US".into(), udp }),
        }
    }

    /// What is due, as server, complete or not, exit.
    fn plan(db: &Connection, now: i64) -> Vec<(i64, bool, i64)> {
        let mut plan = vec![];
        for job in due(db, &[1, 2], now).unwrap() {
            plan.extend(job.exits.iter().map(|e| (job.node_id, job.complete, e.id)));
        }
        plan
    }

    fn tell(db: &Connection, node: i64, check: ExitCheck, now: i64) {
        record(db, node, &[spec(db, node, check.id).unwrap()], &[check], now).unwrap();
    }

    #[test]
    fn exits_in_use_are_checked_often_where_they_are_used_and_the_others_daily() {
        let (db, [used, free]) = setup();
        let start = 10 * DAY;
        let first = plan(&db, start);
        assert!(first.contains(&(1, true, used)), "{first:?}");
        assert_eq!(first.iter().filter(|j| j.2 == free).count(), 1, "one server is enough");
        assert_eq!(first.len(), 2);

        tell(&db, 1, found(used, None, Some(true)), start);
        tell(&db, 2, found(free, None, Some(false)), start);
        assert!(plan(&db, start + PAUSE - 1).is_empty());
        assert_eq!(plan(&db, start + PAUSE), [(1, false, used)]);
        // After a failure soon again, and completely.
        tell(&db, 1, found(used, Some("no"), None), start + PAUSE);
        assert_eq!(plan(&db, start + PAUSE + RETRY), [(1, true, used)]);
        tell(&db, 1, found(used, Some("no"), None), start + PAUSE + RETRY);
        assert!(plan(&db, start + PAUSE + 2 * RETRY).is_empty());
        assert_eq!(plan(&db, start + DAY).len(), 2);

        // What a server found out about an exit decides what it is told about it.
        assert!(spec(&db, 1, used).unwrap().udp && !spec(&db, 1, free).unwrap().udp);
        db.execute("UPDATE exits SET enabled = 0", []).unwrap();
        assert!(plan(&db, start + 2 * DAY).is_empty());
    }

    #[test]
    fn results_about_an_exit_that_has_changed_meanwhile_do_not_count() {
        let (db, [used, _]) = setup();
        let asked = [spec(&db, 1, used).unwrap()];
        db.execute("UPDATE exits SET port = 9 WHERE id = ?1", [used]).unwrap();
        record(&db, 1, &asked, &[found(used, None, Some(true))], 100).unwrap();
        assert!(latest(&db, 100).unwrap().is_empty());
        assert_eq!(exits::get(&db, used).unwrap().ip, "");
    }

    #[test]
    fn admins_hear_once_that_an_exit_broke_and_once_that_it_works_again() {
        let (mut db, [used, free]) = setup();
        let mut check = |minute: i64, error: Option<&str>| {
            let now = 10 * DAY + minute * 60;
            tell(&db, 1, found(used, error, None), now);
            tell(&db, 2, found(free, Some("nobody cares"), None), now);
            let news = news(&mut db, now).unwrap();
            let state = state(&exits::get(&db, used).unwrap(), &latest(&db, now).unwrap()[&used]);
            (news, state)
        };
        assert_eq!(check(0, None), (News::default(), "works"));
        assert_eq!(check(5, Some("silent")), (News::default(), "broken"));
        let broken = Trouble {
            title: format!("Exit {used}"),
            error: "silent".into(),
            nodes: vec!["Tokyo".into()],
            customers: vec!["anna".into()],
        };
        assert_eq!(check(6, Some("silent")).0, News { broken: vec![broken], works_again: vec![] });
        assert_eq!(check(11, Some("silent")).0, News::default());
        let good = News { broken: vec![], works_again: vec![format!("Exit {used}")] };
        assert_eq!(check(16, None).0, good);
        assert_eq!(check(21, None).0, News::default());
    }

    #[test]
    fn the_end_of_a_rental_is_announced_once() {
        let (db, [used, free]) = setup();
        let now = 10 * DAY;
        db.execute("UPDATE exits SET expires_at = ?1", [now + 5 * DAY]).unwrap();
        db.execute("UPDATE exits SET expires_at = ?1 WHERE id = ?2", [now + HOUR, used]).unwrap();
        let expected = [(format!("Exit {used}"), now + HOUR, 1)];
        assert_eq!(ending(&db, now, 3).unwrap(), expected);
        assert!(ending(&db, now, 3).unwrap().is_empty());
        assert_eq!(
            ending(&db, now + 3 * DAY, 3).unwrap(),
            [(format!("Exit {free}"), now + 5 * DAY, 0)]
        );
        // Extended, and about to end once more.
        db.execute("UPDATE exits SET expires_at = ?1", [now + 30 * DAY]).unwrap();
        assert_eq!(ending(&db, now + 28 * DAY, 3).unwrap().len(), 2);
    }

    #[test]
    fn asking_for_a_check_reaches_every_server_that_matters() {
        let (db, [used, free]) = setup();
        let jobs = all_of(&db, &[used, free], &[1, 2], 0).unwrap();
        let plan: Vec<_> = jobs.iter().map(|j| (j.node_id, j.exits[0].id, j.complete)).collect();
        assert_eq!(plan, [(1, used, true), (2, free, true)]);
        assert!(all_of(&db, &[used], &[], 0).unwrap().is_empty());
    }
}
