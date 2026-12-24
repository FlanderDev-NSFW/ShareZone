//! SQLite access: one connection behind a mutex, used from blocking tasks.
//! Fine for a household-scale server on a Pi; WAL keeps readers cheap.

use std::{path::Path, sync::{Arc, Mutex}};

use rusqlite::Connection;

use crate::error::{AppError, AppResult};

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

const MIGRATIONS: &[&str] = &[
    // v1 — initial schema
    r#"
    CREATE TABLE users(
        id TEXT PRIMARY KEY,
        username TEXT NOT NULL UNIQUE,
        pw_hash TEXT NOT NULL,
        role TEXT NOT NULL,
        disabled INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE invites(
        token_hash TEXT PRIMARY KEY,
        created_by TEXT,
        role TEXT NOT NULL,
        zone_id TEXT,
        zone_role TEXT,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        used_by TEXT,
        used_at INTEGER
    );
    CREATE TABLE devices(
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL REFERENCES users(id),
        name TEXT NOT NULL,
        platform TEXT NOT NULL,
        state TEXT NOT NULL,
        cert_json TEXT,
        created_at INTEGER NOT NULL,
        last_seen INTEGER NOT NULL
    );
    CREATE INDEX devices_user ON devices(user_id);
    CREATE TABLE challenges(
        id TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        device_id TEXT NOT NULL,
        nonce BLOB NOT NULL,
        expires_at INTEGER NOT NULL
    );
    CREATE TABLE sessions(
        token_hash TEXT PRIMARY KEY,
        user_id TEXT NOT NULL,
        device_id TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        last_used INTEGER NOT NULL
    );
    CREATE TABLE push_endpoints(
        device_id TEXT PRIMARY KEY,
        url TEXT NOT NULL,
        p256dh TEXT NOT NULL,
        auth TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE device_addrs(
        device_id TEXT PRIMARY KEY,
        json TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE zones(
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        created_by TEXT NOT NULL,
        expiry_days INTEGER NOT NULL DEFAULT 7,
        strip_gps_default INTEGER NOT NULL DEFAULT 0,
        auto_join_new_devices INTEGER NOT NULL DEFAULT 1,
        current_epoch INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE zone_members(
        zone_id TEXT NOT NULL,
        user_id TEXT NOT NULL,
        role TEXT NOT NULL,
        PRIMARY KEY(zone_id, user_id)
    );
    CREATE INDEX zone_members_user ON zone_members(user_id);
    CREATE TABLE zone_pending(
        zone_id TEXT NOT NULL,
        user_id TEXT NOT NULL,
        role TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY(zone_id, user_id)
    );
    CREATE TABLE zone_devices(
        zone_id TEXT NOT NULL,
        device_id TEXT NOT NULL,
        allowed INTEGER NOT NULL,
        PRIMARY KEY(zone_id, device_id)
    );
    CREATE TABLE roster_ops(
        zone_id TEXT NOT NULL,
        seq INTEGER NOT NULL,
        json TEXT NOT NULL,
        hash TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY(zone_id, seq)
    );
    CREATE TABLE zone_keys(
        zone_id TEXT NOT NULL,
        epoch INTEGER NOT NULL,
        device_id TEXT NOT NULL,
        envelope BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY(zone_id, epoch, device_id)
    );
    CREATE TABLE counters(name TEXT PRIMARY KEY, value INTEGER NOT NULL);
    INSERT INTO counters VALUES ('entry_rev', 0);
    CREATE TABLE entries(
        id TEXT PRIMARY KEY,
        rev INTEGER NOT NULL,
        zone_id TEXT NOT NULL,
        source_device TEXT NOT NULL,
        epoch INTEGER NOT NULL,
        meta_ct BLOB NOT NULL,
        thumb_ct BLOB,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        deleted INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX entries_zone_rev ON entries(zone_id, rev);
    CREATE TABLE requests(
        id TEXT PRIMARY KEY,
        entry_id TEXT NOT NULL,
        zone_id TEXT NOT NULL,
        requester_device TEXT NOT NULL,
        source_device TEXT NOT NULL,
        status TEXT NOT NULL,
        detail TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE INDEX requests_source ON requests(source_device, status);
    CREATE INDEX requests_requester ON requests(requester_device, status);
    CREATE TABLE events(
        cursor INTEGER PRIMARY KEY AUTOINCREMENT,
        kind TEXT NOT NULL,
        zone_id TEXT,
        user_id TEXT,
        payload TEXT NOT NULL,
        at INTEGER NOT NULL
    );
    CREATE INDEX events_zone ON events(zone_id, cursor);
    CREATE INDEX events_user ON events(user_id, cursor);
    "#,
    // v2 — `entry_added` events carried a copy of the entry's encrypted details, which outlived
    // the entry when it was deleted or expired. No client ever read it.
    "UPDATE events SET payload = json_remove(payload, '$.meta_ct') WHERE kind = 'entry_added';",
];

impl Db {
    /// `store_lists`: see [`crate::Config::store_lists`].
    pub fn open(path: &Path, store_lists: bool) -> anyhow::Result<Self> {
        let mut conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Overwrite what is deleted instead of leaving it in free pages of the file.
        conn.pragma_update(None, "secure_delete", "ON")?;
        let mut changed = migrate(&mut conn)?;
        if !store_lists {
            changed |= keep_in_memory(&conn)?;
        }
        if changed {
            scrub(&conn)?;
        }
        Ok(Db(Arc::new(Mutex::new(conn))))
    }

    /// Run `f` on the connection in a blocking task.
    pub async fn call<T, F>(&self, f: F) -> AppResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> AppResult<T> + Send + 'static,
    {
        let db = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = db.lock().map_err(|_| AppError::Internal("db mutex poisoned".into()))?;
            f(&mut conn)
        })
        .await
        .map_err(|e| AppError::Internal(format!("db task: {e}")))?
    }
}

/// Tables that say who shares, asks for and sends what, and from where.
const FILE_TABLES: [&str; 3] = ["entries", "requests", "device_addrs"];

/// For servers that don't store lists: erase what is stored about files, and shadow those
/// tables with empty ones of the same name in memory, which every query then uses instead.
/// Returns whether there was anything to erase.
fn keep_in_memory(conn: &Connection) -> anyhow::Result<bool> {
    let mut erased = 0;
    for t in FILE_TABLES {
        erased += conn.execute(&format!("DELETE FROM main.{t}"), [])?;
    }
    erased += conn.execute("DELETE FROM main.events WHERE kind IN ('entry_added', 'entry_deleted', 'request_incoming', 'request_updated')", [])?;
    if erased > 0 {
        tracing::info!("this server doesn't store file lists: erased {erased} stored rows about files");
    }
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    for t in FILE_TABLES {
        let mut q = conn.prepare("SELECT sql FROM main.sqlite_master WHERE tbl_name = ?1 AND sql IS NOT NULL ORDER BY type DESC")?;
        let sql = q.query_map([t], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        for s in sql {
            let temp = s.replacen("CREATE TABLE ", "CREATE TEMP TABLE ", 1).replacen("CREATE INDEX ", "CREATE INDEX temp.", 1);
            conn.execute_batch(&temp)?;
        }
    }
    Ok(erased > 0)
}

/// Whether this server stores file lists (see [`crate::Config::store_lists`]).
pub fn stores_lists(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row("SELECT NOT EXISTS(SELECT 1 FROM temp.sqlite_master WHERE name = 'entries')", [], |r| r.get(0))
}

/// Rewrite the file without free pages and empty the write-ahead log, so that nothing deleted
/// earlier is left in either.
pub fn scrub(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch("VACUUM;")?;
    truncate_wal(conn)
}

/// Deleted content also sits in the write-ahead log until that is written back.
pub fn truncate_wal(conn: &Connection) -> rusqlite::Result<()> {
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
}

/// Returns whether an existing database was changed.
fn migrate(conn: &mut Connection) -> anyhow::Result<bool> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate() {
        let version = i as i64 + 1;
        if version <= current {
            continue;
        }
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        tracing::info!("database migrated to v{version}");
    }
    Ok(current > 0 && current < MIGRATIONS.len() as i64)
}

/// Bump and return a named counter (used for entry revisions / sync cursors).
pub fn next_counter(conn: &Connection, name: &str) -> rusqlite::Result<i64> {
    conn.query_row(
        "UPDATE counters SET value = value + 1 WHERE name = ?1 RETURNING value",
        [name],
        |r| r.get(0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything SQLite wrote for this database, the write-ahead log included.
    fn raw(path: &Path) -> Vec<u8> {
        let mut all = std::fs::read(path).unwrap();
        for ext in ["-wal", "-journal"] {
            let mut p = path.as_os_str().to_owned();
            p.push(ext);
            all.extend(std::fs::read(p).unwrap_or_default());
        }
        all
    }

    fn contains(hay: &[u8], needle: &str) -> bool {
        hay.windows(needle.len()).any(|w| w == needle.as_bytes())
    }

    #[test]
    fn old_event_copies_of_entry_details_are_erased() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sz.db");
        let secret = "Y2lwaGVydGV4dC1vZi1hLWRlbGV0ZWQtZmlsZQ";
        {
            let c = Connection::open(&path).unwrap();
            c.pragma_update(None, "journal_mode", "WAL").unwrap();
            c.execute_batch(MIGRATIONS[0]).unwrap();
            c.pragma_update(None, "user_version", 1).unwrap();
            let payload = format!(r#"{{"id":"e1","meta_ct":"{secret}","has_thumb":true}}"#);
            c.execute("INSERT INTO events(kind, zone_id, payload, at) VALUES ('entry_added', 'z', ?1, 1)", [&payload]).unwrap();
            c.execute("INSERT INTO events(kind, zone_id, payload, at) VALUES ('entry_added', 'z', ?1, 2)", [&payload]).unwrap();
            // Deleted before the update: only in free space now.
            c.execute("DELETE FROM events WHERE cursor = 2", []).unwrap();
        }
        assert!(contains(&raw(&path), secret));
        let db = Db::open(&path, true).unwrap();
        let kept: String = db.0.lock().unwrap().query_row("SELECT payload FROM events", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, r#"{"id":"e1","has_thumb":true}"#);
        assert!(!contains(&raw(&path), secret));
    }
}
