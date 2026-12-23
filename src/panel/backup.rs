//! Backups: a consistent copy of the database while the panel keeps running, and the way back.

use super::{App, db, db_path, settings::Settings};
use anyhow::{Context, Result, bail, ensure};
use chrono::DateTime;
use rusqlite::{Connection, OpenFlags, backup::Backup};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const WAITING: &str = "restore.db";

pub fn backup_dir(dir: &Path) -> PathBuf {
    dir.join("backups")
}

/// Copies the database into `target`, including changes that are still in the write-ahead log.
fn copy(from: &Connection, target: &Path) -> Result<()> {
    let mut copy = Connection::open(target)?;
    // In steps, so that a large database does not hold everything up.
    Backup::new(from, &mut copy)?.run_to_completion(1000, Duration::ZERO, None)?;
    copy.pragma_update(None, "journal_mode", "DELETE")?;
    Ok(())
}

/// The whole panel in one file. It contains every key, so treat it like a password.
pub async fn create(app: &App) -> Result<Vec<u8>> {
    let dir = app.dir.clone();
    app.db
        .call(move |db| {
            let path = dir.join(format!("download-{}.db", uuid::Uuid::new_v4()));
            let data = copy(db, &path).and_then(|()| Ok(std::fs::read(&path)?));
            let _ = std::fs::remove_file(&path);
            data
        })
        .await
}

/// The daily copy on the panel's own disk.
pub async fn create_daily(app: &App, now: i64) -> Result<()> {
    let (dir, settings) = (backup_dir(&app.dir), app.settings());
    app.db
        .call(move |db| {
            std::fs::create_dir_all(&dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            }
            copy(db, &dir.join(file_name(&settings, now)))?;
            let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)?
                .flatten()
                .map(|e| e.path())
                .filter(|p| is_backup(p))
                .collect();
            files.sort();
            let excess = files.len().saturating_sub(settings.backups_to_keep.max(1) as usize);
            for old in &files[..excess] {
                std::fs::remove_file(old)?;
            }
            Ok(())
        })
        .await
}

pub fn file_name(settings: &Settings, now: i64) -> String {
    let date =
        DateTime::from_timestamp(now, 0).unwrap_or_default().with_timezone(&settings.offset());
    format!("nodepanel-{}.db", date.format("%Y-%m-%d-%H%M"))
}

fn is_backup(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.starts_with("nodepanel-") && name.ends_with(".db")
}

/// Checks an uploaded backup and puts it in place for the next start.
pub fn prepare_restore(dir: &Path, data: &[u8]) -> Result<Settings> {
    let path = dir.join(WAITING);
    let checking = dir.join("restore-check.db");
    db::write_private(&checking, data)?;
    let checked = check(&checking);
    if checked.is_ok() {
        std::fs::rename(&checking, &path)?;
    } else {
        let _ = std::fs::remove_file(&checking);
    }
    checked
}

fn check(path: &Path) -> Result<Settings> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let healthy: String = connection
        .query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))
        .context("this file is not a NodePanel backup")?;
    ensure!(healthy == "ok", "the backup is damaged: {healthy}");
    let mut connection = connection;
    // Also refuses backups from a newer version.
    db::prepare(&mut connection)?;
    connection.pragma_update(None, "journal_mode", "DELETE")?;
    let Some(settings) = Settings::load(&connection)? else {
        bail!("this file is not a NodePanel backup");
    };
    let admins: i64 = connection.query_row("SELECT COUNT(*) FROM admins", [], |r| r.get(0))?;
    ensure!(admins > 0, "the backup has no admin account");
    Ok(settings)
}

/// Swaps in a restored database before the panel opens it. The current one is kept.
pub fn finish_restore(dir: &Path) -> Result<()> {
    let (waiting, current) = (dir.join(WAITING), db_path(dir));
    if !waiting.exists() {
        return Ok(());
    }
    if current.exists() {
        // Fold the write-ahead log into the file, so that the kept copy is complete.
        Connection::open(&current)?.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        std::fs::rename(&current, dir.join("before-restore.db"))?;
    }
    for leftover in ["panel.db-wal", "panel.db-shm"] {
        let _ = std::fs::remove_file(dir.join(leftover));
    }
    std::fs::rename(&waiting, &current)?;
    tracing::info!("the backup was restored; the previous data is in before-restore.db");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::db::Db;

    #[test]
    fn a_backup_can_be_restored_and_junk_is_refused() {
        let dir = std::env::temp_dir().join(format!("np-backup-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&db_path(&dir)).unwrap();
        db.call_sync(|db| {
            Settings { brand: "first".into(), ..Default::default() }.save(db)?;
            db.execute(
                "INSERT INTO admins (username, password_hash, created_at) VALUES ('a', 'x', 0)",
                [],
            )?;
            copy(db, &dir.join("copy.db"))?;
            Settings { brand: "second".into(), ..Default::default() }.save(db)
        })
        .unwrap();
        drop(db);

        assert!(prepare_restore(&dir, b"not a database at all").is_err());
        assert!(!dir.join(WAITING).exists());

        let backup = std::fs::read(dir.join("copy.db")).unwrap();
        assert_eq!(prepare_restore(&dir, &backup).unwrap().brand, "first");
        finish_restore(&dir).unwrap();
        let brand = |file: &str| {
            Settings::load(&Connection::open(dir.join(file)).unwrap()).unwrap().unwrap().brand
        };
        assert_eq!(brand("panel.db"), "first");
        assert_eq!(brand("before-restore.db"), "second");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
