//! The device's local state in one SQLite file: identity and session, verified trust (pinned
//! anchors, roster heads, zone keys), the index of files detected on this device and their
//! publication state per zone, and the decrypted cache of other devices' entries.

use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Mutex, MutexGuard},
};

use rusqlite::{Connection, OptionalExtension, params};
use sharezone_crypto::{
    ZoneKey,
    cert::{NewChain, UserTrust},
};
use sharezone_proto::{EntryId, UserId, ZoneId};
use uuid::Uuid;

use crate::meta::{EntryKind, EntryMeta};

pub type StoreResult<T> = Result<T, rusqlite::Error>;

const MIGRATIONS: &[&str] = &[r#"
    CREATE TABLE kv(k TEXT PRIMARY KEY, v BLOB NOT NULL);
    CREATE TABLE trust(user_id TEXT PRIMARY KEY, anchor TEXT, trusted TEXT NOT NULL);
    CREATE TABLE zone_keys(zone_id TEXT NOT NULL, epoch INTEGER NOT NULL, key BLOB NOT NULL, PRIMARY KEY(zone_id, epoch));
    -- Verified roster prefix: a later log must extend it (detects a server rewriting history).
    CREATE TABLE roster_hashes(zone_id TEXT NOT NULL, seq INTEGER NOT NULL, hash TEXT NOT NULL, PRIMARY KEY(zone_id, seq));
    CREATE TABLE zone_prefs(
        zone_id TEXT PRIMARY KEY,
        publish INTEGER NOT NULL DEFAULT 1,
        publish_since INTEGER NOT NULL,
        auto_pull INTEGER NOT NULL DEFAULT 0,
        entry_cursor INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE scan_cursors(volume TEXT PRIMARY KEY, version TEXT NOT NULL, generation INTEGER NOT NULL);
    CREATE TABLE local_files(
        id INTEGER PRIMARY KEY,
        volume TEXT NOT NULL,
        media_id INTEGER NOT NULL,
        uri TEXT NOT NULL,
        name TEXT NOT NULL,
        size INTEGER NOT NULL,
        mime TEXT NOT NULL,
        kind TEXT NOT NULL,
        taken_at INTEGER,
        added_at INTEGER NOT NULL,
        hash BLOB,
        duplicate_of INTEGER,
        thumb BLOB,
        deleted INTEGER NOT NULL DEFAULT 0,
        UNIQUE(volume, media_id)
    );
    CREATE INDEX local_files_hash ON local_files(hash);
    -- state: pending → published → delete_pending → deleted
    CREATE TABLE publications(
        local_id INTEGER NOT NULL REFERENCES local_files(id),
        zone_id TEXT NOT NULL,
        entry_id TEXT NOT NULL UNIQUE,
        state TEXT NOT NULL,
        PRIMARY KEY(local_id, zone_id)
    );
    CREATE TABLE remote_entries(
        zone_id TEXT NOT NULL,
        entry_id TEXT NOT NULL,
        source_device TEXT NOT NULL,
        seq INTEGER NOT NULL,
        meta TEXT,
        thumb BLOB,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        deleted INTEGER NOT NULL,
        -- why an entry couldn't be shown (no key, untrusted source, bad ciphertext); NULL = fine
        problem TEXT,
        PRIMARY KEY(zone_id, entry_id)
    );
"#, r#"
    -- M4: files this device received, so lists can offer "open" instead of "download".
    CREATE TABLE downloads(
        entry_id TEXT PRIMARY KEY,
        zone_id TEXT NOT NULL,
        path TEXT NOT NULL,
        at INTEGER NOT NULL
    );
"#, r#"
    -- M5: the published variant had its GPS data removed (the hash is of the stripped bytes).
    ALTER TABLE local_files ADD COLUMN gps_stripped INTEGER NOT NULL DEFAULT 0;
    -- M5 auto-pull: only entries created after it was switched on are fetched.
    ALTER TABLE zone_prefs ADD COLUMN auto_pull_since INTEGER NOT NULL DEFAULT 0;
    -- Downloads tried by auto-pull, so a failing entry isn't retried forever.
    CREATE TABLE pull_attempts(entry_id TEXT PRIMARY KEY, tries INTEGER NOT NULL, last_at INTEGER NOT NULL);
"#, r#"
    -- Users who lost all devices and started over (DESIGN.md §5.6): devices of earlier chains,
    -- and a new chain waiting for a confirmation with the anchors skipped before it.
    ALTER TABLE trust ADD COLUMN history TEXT NOT NULL DEFAULT '[]';
    ALTER TABLE trust ADD COLUMN unconfirmed TEXT;
    ALTER TABLE trust ADD COLUMN skipped TEXT NOT NULL DEFAULT '[]';
"#, r#"
    -- Servers that don't store lists (DESIGN.md §14): every device keeps the signed items of
    -- all devices it knows of, its own included, and passes them on.
    CREATE TABLE list_items(
        zone_id TEXT NOT NULL,
        entry_id TEXT NOT NULL,
        source_device TEXT NOT NULL,
        seq INTEGER NOT NULL,
        removed INTEGER NOT NULL,
        -- as this device sees it: a source can't make its files stay longer than the zone allows
        expires_at INTEGER NOT NULL,
        item TEXT NOT NULL,
        PRIMARY KEY(zone_id, entry_id)
    );
    CREATE INDEX list_items_seq ON list_items(zone_id, source_device, seq);
    -- How much of each device's list arrived: from anyone, and from that device itself (a third
    -- device could leave something out).
    CREATE TABLE list_cursors(
        zone_id TEXT NOT NULL,
        source_device TEXT NOT NULL,
        seq INTEGER NOT NULL,
        direct_seq INTEGER NOT NULL,
        PRIMARY KEY(zone_id, source_device)
    );
    -- How much of this device's own list each other device has.
    CREATE TABLE list_peers(
        zone_id TEXT NOT NULL,
        device_id TEXT NOT NULL,
        own_seq INTEGER NOT NULL,
        PRIMARY KEY(zone_id, device_id)
    );
"#];

/// Auto-pull gives up on an entry after this many tries, and waits this long between them.
const PULL_TRIES: i64 = 3;
const PULL_RETRY_MS: i64 = 10 * 60 * 1000;

/// Volume name for files handed to ShareZone through the share sheet. They are published only to
/// the zone the user picked ([`Store::queue_publication`]), never automatically.
pub const SHARED_VOLUME: &str = "shared";

const TRUST_COLS: &str = "anchor, trusted, history, unconfirmed, skipped";

/// `TRUST_COLS`, starting at column `at`.
fn trust_row(r: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<UserTrust> {
    let set = |i: usize| -> rusqlite::Result<BTreeSet<String>> { Ok(serde_json::from_str(&r.get::<_, String>(at + i)?).unwrap_or_default()) };
    let skipped = set(4)?;
    Ok(UserTrust {
        anchor: r.get(at)?,
        trusted: set(1)?,
        history: set(2)?,
        unconfirmed: r.get::<_, Option<String>>(at + 3)?.map(|anchor| NewChain { anchor, skipped }),
    })
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock after 1970").as_millis() as i64
}

/// A file the platform layer found (e.g. a MediaStore row).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedFile {
    pub volume: String,
    pub media_id: i64,
    /// Where the platform can open it again (content URI or path).
    pub uri: String,
    pub name: String,
    pub size: u64,
    pub mime: String,
    pub kind: EntryKind,
    pub taken_at: Option<i64>,
    /// When it appeared on the device (Unix ms); only recent files are published.
    pub added_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectOutcome {
    /// New file: hash it next (see [`Store::files_needing_hash`]).
    New(i64),
    /// Already indexed. Edits and renames are ignored by design.
    Known(i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFile {
    pub id: i64,
    pub file: DetectedFile,
    pub hash: Option<[u8; 32]>,
    pub duplicate_of: Option<i64>,
    pub deleted: bool,
    /// `hash` is of the GPS-stripped variant, which is what gets sent (see [`crate::gps`]).
    pub gps_stripped: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CachedEntry {
    pub zone_id: ZoneId,
    pub entry_id: EntryId,
    pub source_device: String,
    pub meta: Option<EntryMeta>,
    pub thumb: Option<Vec<u8>>,
    pub created_at: i64,
    pub expires_at: i64,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPublication {
    pub entry_id: EntryId,
    pub local_id: i64,
    pub thumb: Option<Vec<u8>>,
}

pub struct Store {
    conn: Mutex<Connection>,
}

pub(crate) fn uuid(s: String) -> rusqlite::Result<Uuid> {
    Uuid::parse_str(&s).map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}

impl Store {
    pub fn open(path: &Path) -> StoreResult<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn in_memory() -> StoreResult<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut c: Connection) -> StoreResult<Self> {
        c.pragma_update(None, "journal_mode", "WAL")?;
        c.pragma_update(None, "foreign_keys", "ON")?;
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        for (i, m) in MIGRATIONS.iter().enumerate().skip(v as usize) {
            let tx = c.transaction()?;
            tx.execute_batch(m)?;
            tx.pragma_update(None, "user_version", (i + 1) as i64)?;
            tx.commit()?;
        }
        Ok(Self { conn: Mutex::new(c) })
    }

    pub(crate) fn c(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    // ------------------------------------------------------------ kv

    pub fn get(&self, k: &str) -> StoreResult<Option<Vec<u8>>> {
        self.c().query_row("SELECT v FROM kv WHERE k = ?1", [k], |r| r.get(0)).optional()
    }

    pub fn get_str(&self, k: &str) -> StoreResult<Option<String>> {
        Ok(self.get(k)?.and_then(|v| String::from_utf8(v).ok()))
    }

    pub fn set(&self, k: &str, v: &[u8]) -> StoreResult<()> {
        self.c().execute("INSERT OR REPLACE INTO kv(k, v) VALUES (?1, ?2)", params![k, v]).map(|_| ())
    }

    pub fn remove(&self, k: &str) -> StoreResult<()> {
        self.c().execute("DELETE FROM kv WHERE k = ?1", [k]).map(|_| ())
    }

    // ------------------------------------------------------------ trust

    pub fn user_trust(&self, user: &UserId) -> StoreResult<UserTrust> {
        Ok(self
            .c()
            .query_row(&format!("SELECT {TRUST_COLS} FROM trust WHERE user_id = ?1"), [user.to_string()], |r| trust_row(r, 0))
            .optional()?
            .unwrap_or_default())
    }

    pub fn set_user_trust(&self, user: &UserId, t: &UserTrust) -> StoreResult<()> {
        let set = |s: &BTreeSet<String>| serde_json::to_string(s).expect("set serializes");
        let new = t.unconfirmed.as_ref();
        self.c()
            .execute(
                "INSERT OR REPLACE INTO trust(user_id, anchor, trusted, history, unconfirmed, skipped) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![user.to_string(), t.anchor, set(&t.trusted), set(&t.history), new.map(|n| &n.anchor), new.map_or("[]".into(), |n| set(&n.skipped))],
            )
            .map(|_| ())
    }

    fn all_trust(&self) -> StoreResult<Vec<(UserId, UserTrust)>> {
        let c = self.c();
        let mut q = c.prepare(&format!("SELECT user_id, {TRUST_COLS} FROM trust"))?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, trust_row(r, 1)?)))?;
        rows.map(|r| r.and_then(|(u, t)| Ok((uuid(u)?, t)))).collect()
    }

    /// The user a device belongs to, if this client has verified its certificate.
    pub fn trusted_device_user(&self, device: &str) -> StoreResult<Option<UserId>> {
        Ok(self.all_trust()?.into_iter().find(|(_, t)| t.trusted.contains(device)).map(|(u, _)| u))
    }

    /// Like [`Store::trusted_device_user`], including devices from before their user started
    /// over: only for signatures on roster ops.
    pub fn signer_user(&self, device: &str) -> StoreResult<Option<UserId>> {
        Ok(self.all_trust()?.into_iter().find(|(_, t)| t.may_have_signed(device)).map(|(u, _)| u))
    }

    /// Users who started over and wait for a confirmation.
    pub fn unconfirmed_users(&self) -> StoreResult<Vec<(UserId, NewChain)>> {
        Ok(self.all_trust()?.into_iter().filter_map(|(u, t)| Some((u, t.unconfirmed?))).collect())
    }

    /// Look at all entries again at the next sync (trust or keys changed).
    pub fn refetch_entries(&self) -> StoreResult<()> {
        self.c().execute("UPDATE zone_prefs SET entry_cursor = 0", []).map(|_| ())
    }

    // ------------------------------------------------------------ zones

    pub fn zone_key(&self, zone: &ZoneId, epoch: u32) -> StoreResult<Option<ZoneKey>> {
        let k: Option<Vec<u8>> = self
            .c()
            .query_row("SELECT key FROM zone_keys WHERE zone_id = ?1 AND epoch = ?2", params![zone.to_string(), epoch], |r| r.get(0))
            .optional()?;
        Ok(k.and_then(|k| <[u8; 32]>::try_from(k.as_slice()).ok()).map(|k| ZoneKey::from_bytes(epoch, k)))
    }

    pub fn put_zone_key(&self, zone: &ZoneId, key: &ZoneKey) -> StoreResult<()> {
        self.c()
            .execute(
                "INSERT OR IGNORE INTO zone_keys(zone_id, epoch, key) VALUES (?1, ?2, ?3)",
                params![zone.to_string(), key.epoch, key.bytes().as_slice()],
            )
            .map(|_| ())
    }

    pub fn roster_hashes(&self, zone: &ZoneId) -> StoreResult<Vec<String>> {
        let c = self.c();
        let mut q = c.prepare("SELECT hash FROM roster_hashes WHERE zone_id = ?1 ORDER BY seq")?;
        q.query_map([zone.to_string()], |r| r.get(0))?.collect()
    }

    pub fn set_roster_hashes(&self, zone: &ZoneId, hashes: &[String]) -> StoreResult<()> {
        let mut c = self.c();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM roster_hashes WHERE zone_id = ?1", [zone.to_string()])?;
        for (i, h) in hashes.iter().enumerate() {
            tx.execute("INSERT INTO roster_hashes(zone_id, seq, hash) VALUES (?1, ?2, ?3)", params![zone.to_string(), i as i64, h])?;
        }
        tx.commit()
    }

    /// Make sure a zone has a prefs row; a zone joined now publishes files added from now on.
    pub fn ensure_zone(&self, zone: &ZoneId) -> StoreResult<()> {
        self.c()
            .execute("INSERT OR IGNORE INTO zone_prefs(zone_id, publish_since) VALUES (?1, ?2)", params![zone.to_string(), now_ms()])
            .map(|_| ())
    }

    pub fn set_zone_publish(&self, zone: &ZoneId, publish: bool) -> StoreResult<()> {
        self.ensure_zone(zone)?;
        // Re-enabling starts from now, so files from the paused period aren't flooded in.
        self.c()
            .execute(
                "UPDATE zone_prefs SET publish = ?2, publish_since = CASE WHEN ?2 = 1 AND publish = 0 THEN ?3 ELSE publish_since END WHERE zone_id = ?1",
                params![zone.to_string(), publish, now_ms()],
            )
            .map(|_| ())
    }

    /// Whether this device publishes its detected files to `zone` (default on).
    pub fn zone_publish(&self, zone: &ZoneId) -> StoreResult<bool> {
        Ok(self
            .c()
            .query_row("SELECT publish FROM zone_prefs WHERE zone_id = ?1", [zone.to_string()], |r| r.get(0))
            .optional()?
            .unwrap_or(true))
    }

    /// Download new entries of `zone` automatically (only those created from now on).
    pub fn set_auto_pull(&self, zone: &ZoneId, on: bool) -> StoreResult<()> {
        self.ensure_zone(zone)?;
        self.c()
            .execute(
                "UPDATE zone_prefs SET auto_pull = ?2, auto_pull_since = CASE WHEN ?2 = 1 AND auto_pull = 0 THEN ?3 ELSE auto_pull_since END WHERE zone_id = ?1",
                params![zone.to_string(), on, now_ms()],
            )
            .map(|_| ())
    }

    pub fn auto_pull(&self, zone: &ZoneId) -> StoreResult<bool> {
        Ok(self.c().query_row("SELECT auto_pull FROM zone_prefs WHERE zone_id = ?1", [zone.to_string()], |r| r.get(0)).optional()?.unwrap_or(false))
    }

    /// Entries auto-pull should fetch now: from other devices, in zones with auto-pull on,
    /// created since it was switched on, live, not downloaded, and not given up on or tried in
    /// the last minutes. Returns `(zone, entry, mime)`.
    pub fn auto_pull_candidates(&self, me: &str, limit: usize) -> StoreResult<Vec<(ZoneId, EntryId, Option<String>)>> {
        let now = now_ms();
        let c = self.c();
        let mut q = c.prepare(
            "SELECT r.zone_id, r.entry_id, r.meta FROM remote_entries r JOIN zone_prefs z ON z.zone_id = r.zone_id
             WHERE z.auto_pull = 1 AND r.created_at >= z.auto_pull_since AND r.deleted = 0 AND r.problem IS NULL
               AND r.meta IS NOT NULL AND r.expires_at > ?1 AND r.source_device != ?2
               AND NOT EXISTS (SELECT 1 FROM downloads d WHERE d.entry_id = r.entry_id)
               AND NOT EXISTS (SELECT 1 FROM pull_attempts a WHERE a.entry_id = r.entry_id AND (a.tries >= ?3 OR a.last_at > ?4))
             ORDER BY r.created_at LIMIT ?5",
        )?;
        let rows = q.query_map(params![now, me, PULL_TRIES, now - PULL_RETRY_MS, limit as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (z, e, meta) = row?;
            let (Ok(z), Ok(e)) = (Uuid::parse_str(&z), Uuid::parse_str(&e)) else { continue };
            let mime = meta.and_then(|m| serde_json::from_str::<serde_json::Value>(&m).ok()).and_then(|v| v.get("mime")?.as_str().map(String::from));
            out.push((z, e, mime));
        }
        Ok(out)
    }

    /// The same question for one entry of a list that isn't kept in here.
    pub fn should_pull(&self, zone: &ZoneId, entry: &EntryId, created_at: i64) -> StoreResult<bool> {
        self.c().query_row(
            "SELECT EXISTS(SELECT 1 FROM zone_prefs WHERE zone_id = ?1 AND auto_pull = 1 AND auto_pull_since <= ?3)
               AND NOT EXISTS (SELECT 1 FROM downloads WHERE entry_id = ?2)
               AND NOT EXISTS (SELECT 1 FROM pull_attempts WHERE entry_id = ?2 AND (tries >= ?4 OR last_at > ?5))",
            params![zone.to_string(), entry.to_string(), created_at, PULL_TRIES, now_ms() - PULL_RETRY_MS],
            |r| r.get(0),
        )
    }

    /// A download of `entry` started (counts toward auto-pull's retry limit).
    pub fn record_pull_attempt(&self, entry: &EntryId) -> StoreResult<()> {
        self.c()
            .execute(
                "INSERT INTO pull_attempts(entry_id, tries, last_at) VALUES (?1, 1, ?2)
                 ON CONFLICT(entry_id) DO UPDATE SET tries = tries + 1, last_at = ?2",
                params![entry.to_string(), now_ms()],
            )
            .map(|_| ())
    }

    /// Share-sheet copies nobody can request any more: every publication of the file was
    /// deleted, or its entry was deleted or expired. Entries whose listing was already pruned
    /// count as expired once older than the longest expiry (UUIDv7 ids carry their time).
    /// Returns `(local id, path)`.
    pub fn stale_shared_copies(&self) -> StoreResult<Vec<(i64, String)>> {
        const LONGEST_EXPIRY_MS: i64 = 31 * 24 * 3600 * 1000;
        let now = now_ms();
        let c = self.c();
        let mut q = c.prepare(
            "SELECT f.id, f.uri, p.state, p.entry_id, r.deleted, r.expires_at
             FROM local_files f
             LEFT JOIN publications p ON p.local_id = f.id
             LEFT JOIN remote_entries r ON r.entry_id = p.entry_id
             WHERE f.volume = ?1 AND f.deleted = 0",
        )?;
        let rows = q.query_map([SHARED_VOLUME], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<bool>>(4)?, r.get::<_, Option<i64>>(5)?))
        })?;
        let mut alive: std::collections::BTreeMap<i64, (String, bool)> = std::collections::BTreeMap::new();
        for row in rows {
            let (id, uri, state, entry, deleted, expires) = row?;
            let live = match state.as_deref() {
                None => false,
                Some("pending") => true,
                Some("published") => match (deleted, expires) {
                    (Some(d), Some(x)) => !d && x > now,
                    _ => entry
                        .and_then(|e| Uuid::parse_str(&e).ok())
                        .and_then(|u| u.get_timestamp())
                        .map(|t| t.to_unix())
                        .is_none_or(|(secs, _)| (secs as i64) * 1000 + LONGEST_EXPIRY_MS > now),
                },
                Some(_) => false,
            };
            let slot = alive.entry(id).or_insert((uri, false));
            slot.1 |= live;
        }
        Ok(alive.into_iter().filter(|(_, (_, live))| !live).map(|(id, (uri, _))| (id, uri)).collect())
    }

    /// All share-sheet copies with their publications: `(local id, path, [(entry, state)])`.
    #[allow(clippy::type_complexity)]
    pub fn shared_copies(&self) -> StoreResult<Vec<(i64, String, Vec<(EntryId, String)>)>> {
        let c = self.c();
        let mut q = c.prepare(
            "SELECT f.id, f.uri, p.entry_id, p.state FROM local_files f LEFT JOIN publications p ON p.local_id = f.id
             WHERE f.volume = ?1 AND f.deleted = 0 ORDER BY f.id",
        )?;
        let rows = q.query_map([SHARED_VOLUME], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?)))?;
        let mut all: Vec<(i64, String, Vec<(EntryId, String)>)> = vec![];
        for row in rows {
            let (id, uri, entry, state) = row?;
            if all.last().is_none_or(|l| l.0 != id) {
                all.push((id, uri, vec![]));
            }
            if let (Some(e), Some(s), Some(l)) = (entry.and_then(|e| Uuid::parse_str(&e).ok()), state, all.last_mut()) {
                l.2.push((e, s));
            }
        }
        Ok(all)
    }

    /// Forget a share-sheet copy that was removed (its publications are dropped too).
    pub fn drop_shared_copy(&self, id: i64) -> StoreResult<()> {
        let mut c = self.c();
        let tx = c.transaction()?;
        tx.execute("DELETE FROM publications WHERE local_id = ?1 AND state != 'delete_pending'", [id])?;
        tx.execute("UPDATE local_files SET deleted = 1 WHERE id = ?1", [id])?;
        tx.commit()
    }

    pub fn set_zone_publish_since(&self, zone: &ZoneId, since: i64) -> StoreResult<()> {
        self.ensure_zone(zone)?;
        self.c().execute("UPDATE zone_prefs SET publish_since = ?2 WHERE zone_id = ?1", params![zone.to_string(), since]).map(|_| ())
    }

    pub fn forget_zone(&self, zone: &ZoneId) -> StoreResult<()> {
        let mut c = self.c();
        let tx = c.transaction()?;
        let z = zone.to_string();
        for t in ["zone_keys", "roster_hashes", "zone_prefs", "publications", "remote_entries", "list_items", "list_cursors", "list_peers"] {
            tx.execute(&format!("DELETE FROM {t} WHERE zone_id = ?1"), [&z])?;
        }
        tx.commit()
    }

    pub fn entry_cursor(&self, zone: &ZoneId) -> StoreResult<i64> {
        Ok(self
            .c()
            .query_row("SELECT entry_cursor FROM zone_prefs WHERE zone_id = ?1", [zone.to_string()], |r| r.get(0))
            .optional()?
            .unwrap_or(0))
    }

    pub fn set_entry_cursor(&self, zone: &ZoneId, cursor: i64) -> StoreResult<()> {
        self.c().execute("UPDATE zone_prefs SET entry_cursor = ?2 WHERE zone_id = ?1", params![zone.to_string(), cursor]).map(|_| ())
    }

    // ------------------------------------------------------------ local index

    pub fn scan_cursor(&self, volume: &str) -> StoreResult<Option<(String, i64)>> {
        self.c()
            .query_row("SELECT version, generation FROM scan_cursors WHERE volume = ?1", [volume], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
    }

    pub fn set_scan_cursor(&self, volume: &str, version: &str, generation: i64) -> StoreResult<()> {
        self.c()
            .execute("INSERT OR REPLACE INTO scan_cursors(volume, version, generation) VALUES (?1, ?2, ?3)", params![volume, version, generation])
            .map(|_| ())
    }

    pub fn record_detected(&self, f: &DetectedFile) -> StoreResult<DetectOutcome> {
        let c = self.c();
        let existing: Option<i64> = c
            .query_row("SELECT id FROM local_files WHERE volume = ?1 AND media_id = ?2", params![f.volume, f.media_id], |r| r.get(0))
            .optional()?;
        if let Some(id) = existing {
            // Renamed or moved (desktop identities survive that, §12.2): follow the file so it
            // can still be hashed and served. The published name stays: renames are ignored.
            c.execute("UPDATE local_files SET uri = ?2 WHERE id = ?1 AND uri != ?2", params![id, f.uri])?;
            return Ok(DetectOutcome::Known(id));
        }
        c.execute(
            "INSERT INTO local_files(volume, media_id, uri, name, size, mime, kind, taken_at, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![f.volume, f.media_id, f.uri, f.name, f.size as i64, f.mime, f.kind.as_str(), f.taken_at, f.added_at],
        )?;
        Ok(DetectOutcome::New(c.last_insert_rowid()))
    }

    /// Live indexed files of a volume as `(media_id, uri)`, for reconciling against the disk.
    pub fn live_files(&self, volume: &str) -> StoreResult<Vec<(i64, String)>> {
        let c = self.c();
        let mut q = c.prepare("SELECT media_id, uri FROM local_files WHERE volume = ?1 AND deleted = 0")?;
        q.query_map([volume], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }

    /// Update the path of a file that is already indexed, without indexing it if it isn't
    /// (catch-up walks see old files too). Returns whether it was known.
    pub fn follow_known(&self, volume: &str, media_id: i64, uri: &str) -> StoreResult<bool> {
        let n = self.c().execute(
            "UPDATE local_files SET uri = ?3 WHERE volume = ?1 AND media_id = ?2 AND deleted = 0",
            params![volume, media_id, uri],
        )?;
        Ok(n > 0)
    }

    /// Indexed, live files that still need hashing: `(local id, uri)`.
    pub fn files_needing_hash(&self, limit: u32) -> StoreResult<Vec<(i64, String)>> {
        let c = self.c();
        let mut q = c.prepare("SELECT id, uri FROM local_files WHERE hash IS NULL AND deleted = 0 ORDER BY id LIMIT ?1")?;
        q.query_map([limit], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }

    /// Record a file's BLAKE3 hash. A copy of a live file already indexed becomes a duplicate and
    /// is never published. Unique files are queued for every zone that publishes them.
    /// Returns `false` for a duplicate.
    /// [`Store::set_hash`] for a file whose published variant may have had GPS data removed.
    pub fn set_hash_variant(&self, id: i64, hash: &[u8; 32], gps_stripped: bool) -> StoreResult<bool> {
        self.c().execute("UPDATE local_files SET gps_stripped = ?2 WHERE id = ?1", params![id, gps_stripped])?;
        self.set_hash(id, hash)
    }

    pub fn set_hash(&self, id: i64, hash: &[u8; 32]) -> StoreResult<bool> {
        let mut c = self.c();
        let tx = c.transaction()?;
        let dup: Option<i64> = tx
            .query_row(
                "SELECT id FROM local_files WHERE hash = ?1 AND id != ?2 AND deleted = 0 AND duplicate_of IS NULL ORDER BY id LIMIT 1",
                params![hash.as_slice(), id],
                |r| r.get(0),
            )
            .optional()?;
        tx.execute("UPDATE local_files SET hash = ?2, duplicate_of = ?3 WHERE id = ?1", params![id, hash.as_slice(), dup])?;
        let (added_at, volume): (i64, String) =
            tx.query_row("SELECT added_at, volume FROM local_files WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if dup.is_none() && volume != SHARED_VOLUME {
            let zones: Vec<String> = {
                let mut q = tx.prepare("SELECT zone_id FROM zone_prefs WHERE publish = 1 AND publish_since <= ?1")?;
                q.query_map([added_at], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
            };
            for z in zones {
                tx.execute(
                    "INSERT OR IGNORE INTO publications(local_id, zone_id, entry_id, state) VALUES (?1, ?2, ?3, 'pending')",
                    params![id, z, Uuid::now_v7().to_string()],
                )?;
            }
        }
        tx.commit()?;
        Ok(dup.is_none())
    }

    /// Publish a file to one zone explicitly (share-sheet target). Duplicates of already indexed
    /// files are allowed here: the user asked for this one.
    pub fn queue_publication(&self, id: i64, zone: &ZoneId) -> StoreResult<()> {
        self.ensure_zone(zone)?;
        self.c()
            .execute(
                "INSERT OR IGNORE INTO publications(local_id, zone_id, entry_id, state) VALUES (?1, ?2, ?3, 'pending')",
                params![id, zone.to_string(), Uuid::now_v7().to_string()],
            )
            .map(|_| ())
    }

    /// Whether this device already publishes a live file with these bytes to `zone`, so an
    /// explicit share of the same photo doesn't add it twice.
    pub fn publishes_hash(&self, zone: &ZoneId, hash: &[u8; 32]) -> StoreResult<bool> {
        self.c().query_row(
            "SELECT EXISTS(SELECT 1 FROM publications p JOIN local_files f ON f.id = p.local_id
             WHERE p.zone_id = ?1 AND f.hash = ?2 AND f.deleted = 0 AND p.state IN ('pending', 'published'))",
            params![zone.to_string(), hash.as_slice()],
            |r| r.get(0),
        )
    }

    /// This device's publications of live files with these bytes, and their states.
    pub fn publications_of(&self, zone: &ZoneId, hash: &[u8; 32]) -> StoreResult<Vec<(EntryId, String)>> {
        let c = self.c();
        let mut q = c.prepare(
            "SELECT p.entry_id, p.state FROM publications p JOIN local_files f ON f.id = p.local_id
             WHERE p.zone_id = ?1 AND f.hash = ?2 AND f.deleted = 0",
        )?;
        q.query_map(params![zone.to_string(), hash.as_slice()], |r| Ok((uuid(r.get(0)?)?, r.get(1)?)))?.collect()
    }

    /// [`Store::queue_publication`], also if it was published before: as a new entry.
    pub fn publish_anew(&self, id: i64, zone: &ZoneId) -> StoreResult<()> {
        self.ensure_zone(zone)?;
        self.c()
            .execute(
                "INSERT INTO publications(local_id, zone_id, entry_id, state) VALUES (?1, ?2, ?3, 'pending')
                 ON CONFLICT(local_id, zone_id) DO UPDATE SET entry_id = ?3, state = 'pending' WHERE state != 'pending'",
                params![id, zone.to_string(), Uuid::now_v7().to_string()],
            )
            .map(|_| ())
    }

    /// Encrypted later per zone; WebP, ~8–20 KB recommended (the server caps the ciphertext at 64 KB).
    pub fn set_thumbnail(&self, id: i64, thumb: &[u8]) -> StoreResult<()> {
        self.c().execute("UPDATE local_files SET thumb = ?2 WHERE id = ?1", params![id, thumb]).map(|_| ())
    }

    pub fn local_file(&self, id: i64) -> StoreResult<Option<LocalFile>> {
        self.c()
            .query_row(
                "SELECT id, volume, media_id, uri, name, size, mime, kind, taken_at, added_at, hash, duplicate_of, deleted, gps_stripped
                 FROM local_files WHERE id = ?1",
                [id],
                |r| {
                    Ok(LocalFile {
                        id: r.get(0)?,
                        file: DetectedFile {
                            volume: r.get(1)?,
                            media_id: r.get(2)?,
                            uri: r.get(3)?,
                            name: r.get(4)?,
                            size: r.get::<_, i64>(5)? as u64,
                            mime: r.get(6)?,
                            kind: EntryKind::parse(&r.get::<_, String>(7)?),
                            taken_at: r.get(8)?,
                            added_at: r.get(9)?,
                        },
                        hash: r.get::<_, Option<Vec<u8>>>(10)?.and_then(|h| h.try_into().ok()),
                        duplicate_of: r.get(11)?,
                        deleted: r.get(12)?,
                        gps_stripped: r.get(13)?,
                    })
                },
            )
            .optional()
    }

    /// The file is gone from the device: published entries are queued for a propagated delete.
    pub fn mark_deleted(&self, volume: &str, media_id: i64) -> StoreResult<()> {
        let mut c = self.c();
        let tx = c.transaction()?;
        let id: Option<i64> = tx
            .query_row("SELECT id FROM local_files WHERE volume = ?1 AND media_id = ?2 AND deleted = 0", params![volume, media_id], |r| r.get(0))
            .optional()?;
        if let Some(id) = id {
            tx.execute("UPDATE local_files SET deleted = 1, thumb = NULL WHERE id = ?1", [id])?;
            tx.execute("UPDATE publications SET state = 'delete_pending' WHERE local_id = ?1 AND state = 'published'", [id])?;
            tx.execute("DELETE FROM publications WHERE local_id = ?1 AND state = 'pending'", [id])?;
        }
        tx.commit()
    }

    /// Safety net: every live indexed file of `volume` not in `present` was deleted.
    /// Returns how many were marked.
    pub fn reconcile_volume(&self, volume: &str, present: &BTreeSet<i64>) -> StoreResult<usize> {
        let ids: Vec<i64> = {
            let c = self.c();
            let mut q = c.prepare("SELECT media_id FROM local_files WHERE volume = ?1 AND deleted = 0")?;
            q.query_map([volume], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        let missing: Vec<i64> = ids.into_iter().filter(|m| !present.contains(m)).collect();
        for m in &missing {
            self.mark_deleted(volume, *m)?;
        }
        Ok(missing.len())
    }

    /// Up to `limit` pending publications for a zone whose file is hashed and live.
    pub fn pending_publications(&self, zone: &ZoneId, limit: u32) -> StoreResult<Vec<PendingPublication>> {
        let c = self.c();
        let mut q = c.prepare(
            "SELECT p.entry_id, f.id, f.thumb FROM publications p JOIN local_files f ON f.id = p.local_id
             WHERE p.zone_id = ?1 AND p.state = 'pending' AND f.deleted = 0 AND f.hash IS NOT NULL
             ORDER BY f.id LIMIT ?2",
        )?;
        q.query_map(params![zone.to_string(), limit], |r| Ok(PendingPublication { entry_id: uuid(r.get(0)?)?, local_id: r.get(1)?, thumb: r.get(2)? }))?.collect()
    }

    pub fn pending_deletes(&self, zone: &ZoneId) -> StoreResult<Vec<EntryId>> {
        let c = self.c();
        let mut q = c.prepare("SELECT entry_id FROM publications WHERE zone_id = ?1 AND state = 'delete_pending'")?;
        q.query_map([zone.to_string()], |r| uuid(r.get(0)?))?.collect()
    }

    pub fn set_publication_state(&self, entry: &EntryId, state: &str) -> StoreResult<()> {
        self.c().execute("UPDATE publications SET state = ?2 WHERE entry_id = ?1", params![entry.to_string(), state]).map(|_| ())
    }

    /// The file behind an entry this device shares in `zone`.
    pub fn shared_file(&self, zone: &ZoneId, entry: &EntryId) -> StoreResult<Option<LocalFile>> {
        let id: Option<i64> = self
            .c()
            .query_row("SELECT local_id FROM publications WHERE entry_id = ?1 AND zone_id = ?2", params![entry.to_string(), zone.to_string()], |r| r.get(0))
            .optional()?;
        id.map_or(Ok(None), |id| self.local_file(id))
    }

    /// Which local file an entry of ours came from (to serve a request in M4).
    pub fn local_file_for_entry(&self, entry: &EntryId) -> StoreResult<Option<i64>> {
        self.c().query_row("SELECT local_id FROM publications WHERE entry_id = ?1", [entry.to_string()], |r| r.get(0)).optional()
    }

    /// Where this device's own file behind an entry is (content URI or path), if it's still there.
    pub fn own_file(&self, entry: &EntryId) -> StoreResult<Option<String>> {
        let Some(id) = self.local_file_for_entry(entry)? else { return Ok(None) };
        Ok(self.local_file(id)?.filter(|f| !f.deleted).map(|f| f.file.uri))
    }

    // ------------------------------------------------------------ remote entries

    pub fn upsert_remote(&self, e: &CachedEntry, seq: i64, deleted: bool) -> StoreResult<()> {
        let meta = e.meta.as_ref().map(|m| serde_json::to_string(m).expect("meta serializes"));
        self.c()
            .execute(
                "INSERT OR REPLACE INTO remote_entries(zone_id, entry_id, source_device, seq, meta, thumb, created_at, expires_at, deleted, problem)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    e.zone_id.to_string(), e.entry_id.to_string(), e.source_device, seq, meta,
                    e.thumb, e.created_at, e.expires_at, deleted, e.problem
                ],
            )
            .map(|_| ())
    }

    /// Live, unexpired entries of a zone, newest first (including ones with a `problem`).
    pub fn zone_entries(&self, zone: &ZoneId) -> StoreResult<Vec<CachedEntry>> {
        let c = self.c();
        let mut q = c.prepare(
            "SELECT zone_id, entry_id, source_device, meta, thumb, created_at, expires_at, problem FROM remote_entries
             WHERE zone_id = ?1 AND deleted = 0 AND expires_at > ?2 ORDER BY created_at DESC",
        )?;
        q.query_map(params![zone.to_string(), now_ms()], |r| {
            Ok(CachedEntry {
                zone_id: uuid(r.get(0)?)?,
                entry_id: uuid(r.get(1)?)?,
                source_device: r.get(2)?,
                meta: r.get::<_, Option<String>>(3)?.and_then(|m| serde_json::from_str(&m).ok()),
                thumb: r.get(4)?,
                created_at: r.get(5)?,
                expires_at: r.get(6)?,
                problem: r.get(7)?,
            })
        })?
        .collect()
    }

    /// One cached entry, even if deleted or expired (a transfer may still be finishing).
    pub fn remote_entry(&self, zone: &ZoneId, entry: &EntryId) -> StoreResult<Option<CachedEntry>> {
        self.c()
            .query_row(
                "SELECT zone_id, entry_id, source_device, meta, thumb, created_at, expires_at, problem FROM remote_entries
                 WHERE zone_id = ?1 AND entry_id = ?2",
                params![zone.to_string(), entry.to_string()],
                |r| {
                    Ok(CachedEntry {
                        zone_id: uuid(r.get(0)?)?,
                        entry_id: uuid(r.get(1)?)?,
                        source_device: r.get(2)?,
                        meta: r.get::<_, Option<String>>(3)?.and_then(|m| serde_json::from_str(&m).ok()),
                        thumb: r.get(4)?,
                        created_at: r.get(5)?,
                        expires_at: r.get(6)?,
                        problem: r.get(7)?,
                    })
                },
            )
            .optional()
    }

    // ------------------------------------------------------------ downloads

    pub fn record_download(&self, zone: &ZoneId, entry: &EntryId, path: &str) -> StoreResult<()> {
        self.c()
            .execute(
                "INSERT INTO downloads(entry_id, zone_id, path, at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(entry_id) DO UPDATE SET path = excluded.path, at = excluded.at",
                params![entry.to_string(), zone.to_string(), path, now_ms()],
            )
            .map(|_| ())
    }

    /// Where a received entry was saved, if it was.
    pub fn download_path(&self, entry: &EntryId) -> StoreResult<Option<String>> {
        self.c().query_row("SELECT path FROM downloads WHERE entry_id = ?1", [entry.to_string()], |r| r.get(0)).optional()
    }

    /// Drop expired cache rows and forgotten deleted files' publications.
    pub fn prune(&self) -> StoreResult<()> {
        let c = self.c();
        c.execute("DELETE FROM remote_entries WHERE expires_at <= ?1 OR deleted = 1", [now_ms()])?;
        // Removals stay until the file would have expired: until then others may still list it.
        c.execute("DELETE FROM list_items WHERE expires_at <= ?1", [now_ms()])?;
        c.execute("DELETE FROM publications WHERE state = 'deleted'", [])?;
        // Remember received files for a month; after that the entry is long gone anyway.
        c.execute("DELETE FROM downloads WHERE at <= ?1", [now_ms() - 30 * 24 * 3600 * 1000])?;
        c.execute("DELETE FROM pull_attempts WHERE last_at <= ?1", [now_ms() - 30 * 24 * 3600 * 1000])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(media_id: i64, added_at: i64) -> DetectedFile {
        DetectedFile {
            volume: "external_primary".into(),
            media_id,
            uri: format!("content://media/external/images/media/{media_id}"),
            name: format!("IMG_{media_id}.jpg"),
            size: 1000,
            mime: "image/jpeg".into(),
            kind: EntryKind::Photo,
            taken_at: None,
            added_at,
        }
    }

    #[test]
    fn index_dedupe_publish_and_delete() {
        let s = Store::in_memory().unwrap();
        let zone = Uuid::now_v7();
        s.set_zone_publish_since(&zone, 1000).unwrap();

        let DetectOutcome::New(a) = s.record_detected(&file(1, 2000)).unwrap() else { panic!() };
        assert_eq!(s.record_detected(&file(1, 2000)).unwrap(), DetectOutcome::Known(a), "re-detect is a no-op");
        let mut moved = file(1, 2000);
        moved.uri = "/home/u/Pictures/renamed.jpg".into();
        assert_eq!(s.record_detected(&moved).unwrap(), DetectOutcome::Known(a), "a rename keeps the file");
        assert_eq!(s.local_file(a).unwrap().unwrap().file.uri, moved.uri, "and follows its path");
        assert_eq!(s.local_file(a).unwrap().unwrap().file.name, "IMG_1.jpg", "the name stays");
        assert!(s.follow_known("external_primary", 1, "/home/u/Pictures/again.jpg").unwrap());
        assert!(!s.follow_known("external_primary", 99, "/x").unwrap(), "unknown files aren't indexed");
        assert!(s.live_files("external_primary").unwrap().contains(&(1, "/home/u/Pictures/again.jpg".into())));
        let DetectOutcome::New(b) = s.record_detected(&file(2, 2000)).unwrap() else { panic!() };
        let DetectOutcome::New(old) = s.record_detected(&file(3, 500)).unwrap() else { panic!() };
        assert_eq!(s.files_needing_hash(10).unwrap().len(), 3);

        assert!(s.set_hash(a, &[1; 32]).unwrap());
        assert!(!s.set_hash(b, &[1; 32]).unwrap(), "copy of a is a duplicate");
        assert!(s.set_hash(old, &[2; 32]).unwrap());
        let pend = s.pending_publications(&zone, 10).unwrap();
        assert_eq!(pend.len(), 1, "duplicate and pre-join file are not published");
        assert_eq!(pend[0].local_id, a);
        assert_eq!(s.local_file_for_entry(&pend[0].entry_id).unwrap(), Some(a));
        assert_eq!(s.own_file(&pend[0].entry_id).unwrap().as_deref(), Some("/home/u/Pictures/again.jpg"));
        assert_eq!(s.own_file(&Uuid::now_v7()).unwrap(), None, "someone else's entry");

        s.set_publication_state(&pend[0].entry_id, "published").unwrap();
        assert!(s.publishes_hash(&zone, &[1; 32]).unwrap(), "sharing a's bytes again is skipped");
        assert!(!s.publishes_hash(&zone, &[2; 32]).unwrap(), "the pre-join file was never published");
        assert!(!s.publishes_hash(&Uuid::now_v7(), &[1; 32]).unwrap(), "other zones are separate");
        assert_eq!(s.reconcile_volume("external_primary", &BTreeSet::from([2, 3])).unwrap(), 1);
        assert_eq!(s.pending_deletes(&zone).unwrap(), vec![pend[0].entry_id]);
        assert!(s.local_file(a).unwrap().unwrap().deleted);
        assert!(!s.publishes_hash(&zone, &[1; 32]).unwrap(), "after a delete it can be shared again");
    }

    #[test]
    fn unpublished_deletes_just_vanish() {
        let s = Store::in_memory().unwrap();
        let zone = Uuid::now_v7();
        s.set_zone_publish_since(&zone, 0).unwrap();
        let DetectOutcome::New(a) = s.record_detected(&file(1, 10)).unwrap() else { panic!() };
        s.set_hash(a, &[1; 32]).unwrap();
        s.mark_deleted("external_primary", 1).unwrap();
        assert!(s.pending_publications(&zone, 10).unwrap().is_empty());
        assert!(s.pending_deletes(&zone).unwrap().is_empty());
    }

    #[test]
    fn shared_files_go_only_where_asked() {
        let s = Store::in_memory().unwrap();
        let (z1, z2) = (Uuid::now_v7(), Uuid::now_v7());
        s.set_zone_publish_since(&z1, 0).unwrap();
        s.set_zone_publish_since(&z2, 0).unwrap();
        let mut f = file(1, 10);
        f.volume = SHARED_VOLUME.into();
        let DetectOutcome::New(a) = s.record_detected(&f).unwrap() else { panic!() };
        s.set_hash(a, &[9; 32]).unwrap();
        assert!(s.pending_publications(&z1, 10).unwrap().is_empty(), "not auto-published");
        s.queue_publication(a, &z2).unwrap();
        assert!(s.pending_publications(&z1, 10).unwrap().is_empty());
        assert_eq!(s.pending_publications(&z2, 10).unwrap().len(), 1);
    }

    fn remote(zone: ZoneId, entry: Uuid, src: &str, created_at: i64, expires_at: i64) -> CachedEntry {
        CachedEntry {
            zone_id: zone,
            entry_id: entry,
            source_device: src.into(),
            meta: Some(EntryMeta { name: "a.jpg".into(), size: 1, mime: "image/jpeg".into(), kind: EntryKind::Photo, blake3: "00".into(), taken_at: None }),
            thumb: None,
            created_at,
            expires_at,
            problem: None,
        }
    }

    #[test]
    fn auto_pull_takes_new_entries_from_other_devices() {
        let s = Store::in_memory().unwrap();
        let z = Uuid::now_v7();
        let later = now_ms() + 3_600_000;
        let old = Uuid::now_v7();
        s.upsert_remote(&remote(z, old, "other", now_ms() - 1000, later), 1, false).unwrap();
        assert!(s.auto_pull_candidates("me", 10).unwrap().is_empty(), "off by default");
        s.set_auto_pull(&z, true).unwrap();
        assert!(s.auto_pull(&z).unwrap());
        let (new, mine) = (Uuid::now_v7(), Uuid::now_v7());
        s.upsert_remote(&remote(z, new, "other", now_ms() + 5, later), 2, false).unwrap();
        s.upsert_remote(&remote(z, mine, "me", now_ms() + 5, later), 3, false).unwrap();
        // Only the new entry from another device; older ones and our own are left alone.
        assert_eq!(s.auto_pull_candidates("me", 10).unwrap(), vec![(z, new, Some("image/jpeg".into()))]);
        // Tried just now: wait before trying again; downloaded: never again.
        s.record_pull_attempt(&new).unwrap();
        assert!(s.auto_pull_candidates("me", 10).unwrap().is_empty());
        s.c().execute("UPDATE pull_attempts SET last_at = 0", []).unwrap();
        assert_eq!(s.auto_pull_candidates("me", 10).unwrap().len(), 1);
        s.record_download(&z, &new, "/x").unwrap();
        assert!(s.auto_pull_candidates("me", 10).unwrap().is_empty());
    }

    #[test]
    fn stale_share_copies_are_found() {
        let s = Store::in_memory().unwrap();
        let z = Uuid::now_v7();
        s.set_zone_publish_since(&z, 0).unwrap();
        let mut f = file(1, 10);
        f.volume = SHARED_VOLUME.into();
        f.uri = "/data/shared/copy".into();
        let DetectOutcome::New(a) = s.record_detected(&f).unwrap() else { panic!() };
        s.set_hash(a, &[7; 32]).unwrap();
        s.queue_publication(a, &z).unwrap();
        assert!(s.stale_shared_copies().unwrap().is_empty(), "still to be published");
        let entry = s.pending_publications(&z, 10).unwrap()[0].entry_id;
        s.set_publication_state(&entry, "published").unwrap();
        assert!(s.stale_shared_copies().unwrap().is_empty(), "published, listing not fetched yet");
        s.upsert_remote(&remote(z, entry, "me", now_ms() - 10, now_ms() + 1000), 1, false).unwrap();
        assert!(s.stale_shared_copies().unwrap().is_empty(), "live entry");
        s.upsert_remote(&remote(z, entry, "me", now_ms() - 10, now_ms() - 1), 1, false).unwrap();
        assert_eq!(s.stale_shared_copies().unwrap(), vec![(a, "/data/shared/copy".to_string())]);
        s.drop_shared_copy(a).unwrap();
        assert!(s.stale_shared_copies().unwrap().is_empty());
    }

    #[test]
    fn migrations_are_idempotent_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("state.db");
        Store::open(&p).unwrap().set("k", b"v").unwrap();
        assert_eq!(Store::open(&p).unwrap().get("k").unwrap().as_deref(), Some(&b"v"[..]));
    }
}
