//! Books the traffic nodes report.

use super::{customers::CountMode, desired::parse_id, settings::Settings};
use crate::shared::TrafficBatch;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

/// Customers who crossed their quota with this batch.
pub type Depleted = Vec<(i64, String)>;

/// Adds a batch to the books, unless it is the one booked last: agents resend a batch when the
/// confirmation got lost. `previous` is for the machine that was the node before.
pub fn ingest(
    db: &mut Connection,
    settings: &Settings,
    node_id: i64,
    previous: bool,
    batch: &TrafficBatch,
    now: i64,
) -> Result<Depleted> {
    let tx = db.transaction()?;
    let column = if previous { "prev_batch" } else { "last_batch" };
    let (last, rate): (Option<String>, f64) = tx.query_row(
        &format!("SELECT {column}, traffic_rate FROM nodes WHERE id = ?1"),
        [node_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if last.as_deref() == Some(&batch.id) {
        return Ok(vec![]);
    }
    tx.execute(
        &format!("UPDATE nodes SET {column} = ?2 WHERE id = ?1"),
        params![node_id, batch.id],
    )?;

    let mut depleted = vec![];
    let (mut node_up, mut node_down) = (0i64, 0i64);
    {
        let mut mode = tx.prepare_cached("SELECT count_mode FROM users WHERE id = ?1")?;
        // The countdown of an account that starts at first use begins here.
        let mut bill = tx.prepare_cached(
            "UPDATE users SET used_bytes = used_bytes + ?2, total_up = total_up + ?3,
                total_down = total_down + ?4, online_at = ?5,
                expires_at = CASE WHEN expires_at IS NULL AND start_days IS NOT NULL
                                  THEN ?5 + start_days * 86400 ELSE expires_at END,
                start_days = NULL
             WHERE id = ?1
             RETURNING name, quota_bytes, used_bytes",
        )?;
        let mut daily = tx.prepare_cached(
            "INSERT INTO usage_daily (day, user_id, node_id, up, down) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (user_id, day, node_id)
             DO UPDATE SET up = up + excluded.up, down = down + excluded.down",
        )?;
        let day = settings.day(now);
        for t in &batch.users {
            let Some(id) = parse_id(&t.key, "u") else { continue };
            let (up, down) = (amount(t.up), amount(t.down));
            node_up += up;
            node_down += down;
            let mode: Option<Option<CountMode>> = mode.query_row([id], |r| r.get(0)).optional()?;
            // Deleted in the meantime: the node's totals still count it.
            let Some(mode) = mode else { continue };
            let counted = mode.unwrap_or(settings.count_mode).of(up, down);
            let billed = (counted as f64 * rate).round() as i64;
            let (name, quota, used): (String, i64, i64) = bill
                .query_row(params![id, billed, up, down, now], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
            if quota > 0 && used >= quota && used - billed < quota {
                depleted.push((id, name));
            }
            daily.execute(params![day, id, node_id, up, down])?;
        }
        let mut inbound = tx.prepare_cached(
            "UPDATE inbounds SET up = up + ?3, down = down + ?4 WHERE id = ?1 AND node_id = ?2",
        )?;
        for t in &batch.inbounds {
            if let Some(id) = parse_id(&t.key, "in-") {
                inbound.execute(params![id, node_id, amount(t.up), amount(t.down)])?;
            }
        }
        let mut exit =
            tx.prepare_cached("UPDATE exits SET up = up + ?2, down = down + ?3 WHERE id = ?1")?;
        for t in &batch.exits {
            exit.execute(params![t.key, amount(t.up), amount(t.down)])?;
        }
    }
    if node_up + node_down > 0 {
        tx.execute(
            "INSERT INTO usage_hourly (hour, node_id, up, down) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (hour, node_id)
             DO UPDATE SET up = up + excluded.up, down = down + excluded.down",
            params![settings.hour(now), node_id, node_up, node_down],
        )?;
    }
    tx.commit()?;
    Ok(depleted)
}

/// No server moves a petabyte between two reports; anything above is a broken counter.
fn amount(bytes: u64) -> i64 {
    bytes.min(1 << 50) as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        panel::{
            customers::{self, CustomerInput, DAY},
            db::in_memory,
        },
        shared::Traffic,
    };
    use chrono::FixedOffset;

    fn batch(id: &str, key: &str, up: u64, down: u64) -> TrafficBatch {
        TrafficBatch {
            id: id.into(),
            users: vec![Traffic { key: key.into(), up, down }],
            inbounds: vec![Traffic { key: "in-1".into(), up, down }],
            ..Default::default()
        }
    }

    fn setup(rate: f64) -> (Connection, i64) {
        let db = in_memory();
        db.execute(
            "INSERT INTO nodes (id, name, traffic_rate, created_at) VALUES (1, 'A', ?1, 0)",
            [rate],
        )
        .unwrap();
        db.execute_batch(
            "INSERT INTO inbounds (id, node_id, port, dest, server_names, private_key, public_key, short_ids, created_at)
             VALUES (1, 1, 443, '', '[]', '', '', '[]', 0)",
        )
        .unwrap();
        let input = CustomerInput {
            name: "Anna".into(),
            quota_bytes: 1000,
            start_days: Some(30),
            ..Default::default()
        };
        let id = customers::create(&db, &input, 0, FixedOffset::east_opt(0).unwrap()).unwrap();
        (db, id)
    }

    #[test]
    fn a_batch_sent_twice_is_booked_once() {
        let (mut db, id) = setup(1.0);
        let settings = Settings::default();
        let key = format!("u{id}");
        ingest(&mut db, &settings, 1, false, &batch("a", &key, 10, 90), 500).unwrap();
        ingest(&mut db, &settings, 1, false, &batch("a", &key, 10, 90), 510).unwrap();
        ingest(&mut db, &settings, 1, false, &batch("b", &key, 1, 0), 520).unwrap();
        let c = customers::get(&db, id, 520).unwrap();
        assert_eq!((c.used_bytes, c.total_up, c.total_down), (101, 11, 90));
        let (up, down): (i64, i64) = db
            .query_row("SELECT SUM(up), SUM(down) FROM usage_daily", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((up, down), (11, 90));
    }

    #[test]
    fn first_use_starts_the_clock_once() {
        let (mut db, id) = setup(1.0);
        let settings = Settings::default();
        let key = format!("u{id}");
        ingest(&mut db, &settings, 1, false, &batch("a", &key, 1, 1), 5000).unwrap();
        ingest(&mut db, &settings, 1, false, &batch("b", &key, 1, 1), 9000).unwrap();
        let c = customers::get(&db, id, 9000).unwrap();
        assert_eq!((c.expires_at, c.start_days), (Some(5000 + 30 * DAY), None));
    }

    #[test]
    fn the_quota_uses_the_nodes_rate_and_is_reported_when_crossed() {
        let (mut db, id) = setup(2.5);
        let settings = Settings::default();
        let key = format!("u{id}");
        assert!(
            ingest(&mut db, &settings, 1, false, &batch("a", &key, 100, 200), 1)
                .unwrap()
                .is_empty()
        );
        let crossed = ingest(&mut db, &settings, 1, false, &batch("b", &key, 50, 60), 2).unwrap();
        assert_eq!(crossed, [(id, "Anna".to_string())]);
        let c = customers::get(&db, id, 2).unwrap();
        assert_eq!((c.used_bytes, c.status.as_str()), (1025, "depleted"));
        // Real traffic is recorded without the rate.
        assert_eq!((c.total_up, c.total_down), (150, 260));
        assert!(
            ingest(&mut db, &settings, 1, false, &batch("c", &key, 1, 1), 3).unwrap().is_empty()
        );
    }

    #[test]
    fn the_quota_counts_what_the_settings_say_unless_the_customer_differs() {
        let (mut db, id) = setup(2.0);
        let key = format!("u{id}");
        let mut number = 0;
        let mut used = |general: CountMode, own: Option<CountMode>| {
            db.execute("UPDATE users SET used_bytes = 0, count_mode = ?1", [own]).unwrap();
            let settings = Settings { count_mode: general, ..Default::default() };
            number += 1;
            let batch = batch(&number.to_string(), &key, 10, 100);
            ingest(&mut db, &settings, 1, false, &batch, 1).unwrap();
            customers::get(&db, id, 1).unwrap().used_bytes
        };
        assert_eq!(used(CountMode::Both, None), 220);
        assert_eq!(used(CountMode::Down, None), 200);
        assert_eq!(used(CountMode::Up, None), 20);
        assert_eq!(used(CountMode::Up, Some(CountMode::Both)), 220);
        assert_eq!(used(CountMode::Both, Some(CountMode::Down)), 200);
        // What went through is recorded in full all the same.
        let c = customers::get(&db, id, 1).unwrap();
        assert_eq!((c.total_up, c.total_down), (50, 500));
    }

    #[test]
    fn the_machine_from_before_has_books_of_its_own_and_exits_are_counted() {
        let (mut db, id) = setup(1.0);
        db.execute("INSERT INTO exits (id, host, port, created_at) VALUES (4, 'x.com', 1, 0)", [])
            .unwrap();
        let settings = Settings::default();
        let with_exit = |id: &str, key: &str| TrafficBatch {
            exits: vec![Traffic { key: "4".into(), up: 1, down: 2 }],
            ..batch(id, key, 10, 90)
        };
        let key = format!("u{id}");
        for (batch_id, previous) in [("a", false), ("b", true), ("a", false), ("b", true)] {
            ingest(&mut db, &settings, 1, previous, &with_exit(batch_id, &key), 1).unwrap();
        }
        assert_eq!(customers::get(&db, id, 1).unwrap().used_bytes, 200);
        let exit: (i64, i64) =
            db.query_row("SELECT up, down FROM exits", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(exit, (2, 4));
    }

    #[test]
    fn traffic_of_deleted_customers_still_counts_for_the_node() {
        let (mut db, id) = setup(1.0);
        db.execute("DELETE FROM users WHERE id = ?1", [id]).unwrap();
        ingest(&mut db, &Settings::default(), 1, false, &batch("a", &format!("u{id}"), 5, 6), 1)
            .unwrap();
        let total: i64 =
            db.query_row("SELECT SUM(up + down) FROM usage_hourly", [], |r| r.get(0)).unwrap();
        assert_eq!(total, 11);
    }
}
