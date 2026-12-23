//! Books the traffic nodes report.

use super::{desired::parse_id, settings::Settings};
use crate::shared::TrafficBatch;
use anyhow::Result;
use rusqlite::{Connection, params};

/// Customers who crossed their quota with this batch.
pub type Depleted = Vec<(i64, String)>;

/// Adds a batch to the books, unless it is the one booked last: agents resend a batch when the
/// confirmation got lost.
pub fn ingest(
    db: &mut Connection,
    settings: &Settings,
    node_id: i64,
    batch: &TrafficBatch,
    now: i64,
) -> Result<Depleted> {
    let tx = db.transaction()?;
    let (last, rate): (Option<String>, f64) =
        tx.query_row("SELECT last_batch, traffic_rate FROM nodes WHERE id = ?1", [node_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    if last.as_deref() == Some(&batch.id) {
        return Ok(vec![]);
    }
    tx.execute("UPDATE nodes SET last_batch = ?2 WHERE id = ?1", params![node_id, batch.id])?;

    let mut depleted = vec![];
    let (mut node_up, mut node_down) = (0i64, 0i64);
    {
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
            let billed = ((up + down) as f64 * rate).round() as i64;
            let mut rows = bill.query(params![id, billed, up, down, now])?;
            // Deleted in the meantime: the node's totals still count it.
            let Some(row) = rows.next()? else { continue };
            let (name, quota, used): (String, i64, i64) = (row.get(0)?, row.get(1)?, row.get(2)?);
            drop(rows);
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
        ingest(&mut db, &settings, 1, &batch("a", &key, 10, 90), 500).unwrap();
        ingest(&mut db, &settings, 1, &batch("a", &key, 10, 90), 510).unwrap();
        ingest(&mut db, &settings, 1, &batch("b", &key, 1, 0), 520).unwrap();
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
        ingest(&mut db, &settings, 1, &batch("a", &key, 1, 1), 5000).unwrap();
        ingest(&mut db, &settings, 1, &batch("b", &key, 1, 1), 9000).unwrap();
        let c = customers::get(&db, id, 9000).unwrap();
        assert_eq!((c.expires_at, c.start_days), (Some(5000 + 30 * DAY), None));
    }

    #[test]
    fn the_quota_uses_the_nodes_rate_and_is_reported_when_crossed() {
        let (mut db, id) = setup(2.5);
        let settings = Settings::default();
        let key = format!("u{id}");
        assert!(ingest(&mut db, &settings, 1, &batch("a", &key, 100, 200), 1).unwrap().is_empty());
        let crossed = ingest(&mut db, &settings, 1, &batch("b", &key, 50, 60), 2).unwrap();
        assert_eq!(crossed, [(id, "Anna".to_string())]);
        let c = customers::get(&db, id, 2).unwrap();
        assert_eq!((c.used_bytes, c.status.as_str()), (1025, "depleted"));
        // Real traffic is recorded without the rate.
        assert_eq!((c.total_up, c.total_down), (150, 260));
        assert!(ingest(&mut db, &settings, 1, &batch("c", &key, 1, 1), 3).unwrap().is_empty());
    }

    #[test]
    fn traffic_of_deleted_customers_still_counts_for_the_node() {
        let (mut db, id) = setup(1.0);
        db.execute("DELETE FROM users WHERE id = ?1", [id]).unwrap();
        ingest(&mut db, &Settings::default(), 1, &batch("a", &format!("u{id}"), 5, 6), 1).unwrap();
        let total: i64 =
            db.query_row("SELECT SUM(up + down) FROM usage_hourly", [], |r| r.get(0)).unwrap();
        assert_eq!(total, 11);
    }
}
