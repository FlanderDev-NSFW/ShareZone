//! Zones on disk: one SQLite file for all of them. Device keys and zone keys are encrypted with a
//! storage key, which the platform protects (the desktop's keyring, Android's Keystore). The
//! rest, such as names and lists of files, is as readable as the files themselves.
//!
//! Everything about a zone is written in one step: how far a mailbox was read may only be kept
//! together with what was read, or it would be lost.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sharezone_core::KeyWrapper;
use sharezone_crypto::{DeviceKey, hash::Hash};
use sharezone_proto::{EntryId, ZoneId, b64};
use zeroize::Zeroizing;

use crate::{
    Error, Result,
    log::{Log, Op},
    wake::Own,
    zone::Zone,
};

const MIGRATIONS: &[&str] = &["
    CREATE TABLE kv(k TEXT PRIMARY KEY, v BLOB NOT NULL);
    CREATE TABLE zones(zone TEXT PRIMARY KEY, server TEXT NOT NULL, secret BLOB NOT NULL);
    -- In the order they were taken in. Without a number: waiting for others.
    CREATE TABLE ops(zone TEXT NOT NULL REFERENCES zones(zone) ON DELETE CASCADE, nr INTEGER, op TEXT NOT NULL, UNIQUE(zone, nr));
    -- A zone key and how far its mailbox was read, encrypted.
    CREATE TABLE channels(zone TEXT NOT NULL REFERENCES zones(zone) ON DELETE CASCADE, key_id TEXT NOT NULL, state BLOB NOT NULL, PRIMARY KEY(zone, key_id));
    CREATE TABLE notes(zone TEXT NOT NULL REFERENCES zones(zone) ON DELETE CASCADE, about TEXT NOT NULL, id TEXT NOT NULL, note TEXT NOT NULL, PRIMARY KEY(zone, about));
    -- Files of this device that it shares.
    CREATE TABLE files(zone TEXT NOT NULL REFERENCES zones(zone) ON DELETE CASCADE, entry TEXT NOT NULL, path BLOB NOT NULL, size INTEGER NOT NULL, hash BLOB NOT NULL, strip INTEGER NOT NULL, PRIMARY KEY(zone, entry));
    CREATE TABLE previews(zone TEXT NOT NULL REFERENCES zones(zone) ON DELETE CASCADE, hash TEXT NOT NULL, mine INTEGER NOT NULL, data BLOB NOT NULL, PRIMARY KEY(zone, hash));
"];

/// Bytes of other devices' previews to keep, per zone.
const MAX_PREVIEWS: i64 = 64 << 20;

/// A file of this device, as it was when it was listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local {
    pub path: PathBuf,
    pub size: u64,
    /// Of what is handed out, see `strip`.
    pub hash: Hash,
    /// Without the location data in it ([`sharezone_core::gps`]).
    pub strip: bool,
}

#[derive(Serialize, Deserialize)]
struct Secret {
    #[serde(with = "b64")]
    seed: Vec<u8>,
    last: Option<String>,
    push: Option<Own>,
}

/// What [`Zone`] keeps about a key and its mailbox.
#[derive(Serialize, Deserialize)]
pub(crate) struct ChannelState {
    pub nr: u64,
    #[serde(with = "b64")]
    pub key: Vec<u8>,
    pub run: String,
    pub since: u64,
    pub there: BTreeSet<String>,
    pub reads: u32,
    pub mine: bool,
    /// Since when this device has the key.
    #[serde(default)]
    pub at: i64,
}

pub struct Disk {
    c: Mutex<Connection>,
    key: Zeroizing<[u8; 32]>,
    /// What was written last, to leave out what's still the same.
    written: Mutex<HashMap<(ZoneId, String), [u8; 32]>>,
    /// Another version of the program had the file last. What that didn't understand in the
    /// mailboxes it skipped, so they are read from the start once more.
    updated: bool,
}

fn corrupt(_: impl std::fmt::Debug) -> Error {
    Error::Invalid("stored zone")
}

impl Disk {
    /// Open or create the file (`None`: in memory). `wrapper` protects the storage key; without
    /// one it's stored as it is.
    pub fn open(path: Option<&Path>, wrapper: Option<&dyn KeyWrapper>) -> Result<Disk> {
        let mut c = match path {
            Some(p) => {
                private(p).map_err(|e| Error::Disk(e.to_string()))?;
                Connection::open(p)?
            }
            None => Connection::open_in_memory()?,
        };
        // For one program at a time: two with the same device keys would get in each other's way.
        c.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
        c.pragma_update(None, "journal_mode", "WAL")?;
        c.pragma_update(None, "foreign_keys", "ON")?;
        // Old keys shouldn't stay in unused parts of the file.
        c.pragma_update(None, "secure_delete", "ON")?;
        let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        for (i, m) in MIGRATIONS.iter().enumerate().skip(v as usize) {
            let tx = c.transaction()?;
            tx.execute_batch(m)?;
            tx.pragma_update(None, "user_version", (i + 1) as i64)?;
            tx.commit()?;
        }
        let get = |k: &str| c.query_row("SELECT v FROM kv WHERE k = ?1", [k], |r| r.get::<_, Vec<u8>>(0)).optional();
        let put = |k: &str, v: &[u8]| c.execute("INSERT INTO kv(k, v) VALUES (?1, ?2)", params![k, v]);
        let guard = |e: String| Error::Disk(format!("the storage key: {e}"));
        let key = match (get("key")?, get("key_wrapped")?, wrapper) {
            (_, Some(k), Some(w)) => w.unwrap(k).map_err(guard)?,
            // Rather than starting over without the zones.
            (_, Some(_), None) => return Err(guard("it's protected, but nothing was given to open it".into())),
            (Some(k), None, None) => k,
            (plain, None, w) => {
                let k = plain.clone().unwrap_or_else(|| rand::random::<[u8; 32]>().to_vec());
                match w {
                    Some(w) => put("key_wrapped", &w.wrap(k.clone()).map_err(guard)?)?,
                    None => put("key", &k)?,
                };
                if plain.is_some() {
                    c.execute("DELETE FROM kv WHERE k = 'key'", [])?;
                    // Also from the file next to it.
                    c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
                }
                k
            }
        };
        let key = Zeroizing::new(<[u8; 32]>::try_from(key).map_err(corrupt)?);
        let this = env!("CARGO_PKG_VERSION").as_bytes();
        let updated = get("program")?.as_deref() != Some(this);
        Ok(Disk { c: Mutex::new(c), key, written: Default::default(), updated })
    }

    fn c(&self) -> MutexGuard<'_, Connection> {
        self.c.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn seal(&self, zone: &ZoneId, what: &str, plain: &impl Serialize) -> Vec<u8> {
        let plain = Zeroizing::new(serde_json::to_vec(plain).expect("plain data"));
        let nonce: [u8; 24] = rand::random();
        let aad = [b"sharezone/v2/disk\0".as_slice(), zone.as_bytes(), what.as_bytes()].concat();
        let ct = XChaCha20Poly1305::new(self.key.as_ref().into()).encrypt(XNonce::from_slice(&nonce), Payload { msg: &plain, aad: &aad });
        [nonce.as_slice(), &ct.expect("in memory")].concat()
    }

    fn open_sealed<T: for<'a> Deserialize<'a>>(&self, zone: &ZoneId, what: &str, sealed: &[u8]) -> Result<T> {
        let (nonce, ct) = sealed.split_at_checked(24).ok_or(Error::Invalid("stored zone"))?;
        let aad = [b"sharezone/v2/disk\0".as_slice(), zone.as_bytes(), what.as_bytes()].concat();
        let plain = XChaCha20Poly1305::new(self.key.as_ref().into()).decrypt(XNonce::from_slice(nonce), Payload { msg: ct, aad: &aad }).map_err(corrupt)?;
        serde_json::from_slice(&Zeroizing::new(plain)).map_err(corrupt)
    }

    pub fn zones(&self) -> Result<Vec<ZoneId>> {
        let c = self.c();
        let mut q = c.prepare("SELECT zone FROM zones ORDER BY rowid")?;
        let all = q.query_map([], |r| r.get::<_, String>(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
        all.iter().map(|z| z.parse().map_err(corrupt)).collect()
    }

    /// Bring the file up to date with the zone, all of it or nothing.
    pub fn save(&self, z: &Zone) -> Result<()> {
        let id = z.log.zone;
        let zone = id.to_string();
        let mut written = self.written.lock().unwrap_or_else(|p| p.into_inner());
        let mut now: Vec<(String, [u8; 32])> = vec![];
        let mut c = self.c();
        let tx = c.transaction()?;
        // Encrypting makes the same thing look different each time, so compare before that.
        let mut changed = |what: &str, v: &serde_json::Value| {
            let h: [u8; 32] = Sha256::digest(v.to_string()).into();
            let same = written.get(&(id, what.to_string())) == Some(&h);
            now.push((what.into(), h));
            !same
        };
        let secret = Secret { seed: z.key.seed().to_vec(), last: z.last_key(), push: z.push.clone() };
        if changed("zone", &serde_json::to_value(&secret).expect("plain data")) {
            tx.execute(
                "INSERT INTO zones(zone, server, secret) VALUES (?1, ?2, ?3) ON CONFLICT(zone) DO UPDATE SET server = ?2, secret = ?3",
                params![zone, z.server, self.seal(&id, "zone", &secret)],
            )?;
        }
        ops(&tx, &zone, &z.log)?;
        let channels = z.channel_states();
        for (key, state) in &channels {
            if changed(key, &serde_json::to_value(state).expect("plain data")) {
                tx.execute("INSERT OR REPLACE INTO channels(zone, key_id, state) VALUES (?1, ?2, ?3)", params![zone, key, self.seal(&id, key, state)])?;
            }
        }
        prune(&tx, "channels", "key_id", &zone, |k| channels.contains_key(k))?;
        let notes = z.notes();
        let known: HashMap<String, String> = {
            let mut q = tx.prepare("SELECT about, id FROM notes WHERE zone = ?1")?;
            q.query_map([&zone], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<std::result::Result<_, _>>()?
        };
        for (about, (note, text)) in &notes {
            if known.get(about) != Some(note) {
                tx.execute("INSERT OR REPLACE INTO notes(zone, about, id, note) VALUES (?1, ?2, ?3, ?4)", params![zone, about, note, text()])?;
            }
        }
        prune(&tx, "notes", "about", &zone, |a| notes.contains_key(a))?;
        let listed: HashSet<String> = z.files().into_iter().filter_map(|f| f.preview).collect();
        prune(&tx, "previews", "hash", &zone, |h| listed.contains(h))?;
        tx.commit()?;
        // Not before: if it failed, nothing of it is there.
        written.retain(|(z, _), _| *z != id);
        written.extend(now.into_iter().map(|(what, h)| ((id, what), h)));
        Ok(())
    }

    pub fn load(&self, id: &ZoneId) -> Result<Zone> {
        let zone = id.to_string();
        let c = self.c();
        let (server, secret): (String, Vec<u8>) = c.query_row("SELECT server, secret FROM zones WHERE zone = ?1", [&zone], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let secret: Secret = self.open_sealed(id, "zone", &secret)?;
        let seed = Zeroizing::new(<[u8; 32]>::try_from(secret.seed).map_err(corrupt)?);
        let texts = |sql: &str| -> Result<Vec<String>> {
            let mut q = c.prepare(sql)?;
            Ok(q.query_map([&zone], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?)
        };
        // Checked again like any others.
        let mut ops = texts("SELECT op FROM ops WHERE zone = ?1 ORDER BY nr IS NULL, nr")?.into_iter().map(|o| serde_json::from_str::<Op>(&o).map_err(corrupt));
        let mut log = Log::from_genesis(ops.next().ok_or(Error::Invalid("stored zone"))??)?;
        for op in ops {
            log.add(op?)?;
        }
        if log.zone != *id {
            return Err(Error::Invalid("stored zone"));
        }
        let mut channels = BTreeMap::new();
        let mut q = c.prepare("SELECT key_id, state FROM channels WHERE zone = ?1")?;
        for row in q.query_map([&zone], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))? {
            let (key, state) = row?;
            let mut state: ChannelState = self.open_sealed(id, &key, &state)?;
            if self.updated {
                (state.run, state.since) = (String::new(), 0);
            }
            channels.insert(key, state);
        }
        let mut z = Zone::restore(&server, DeviceKey::from_seed(&seed), log, secret.last, channels, texts("SELECT note FROM notes WHERE zone = ?1")?)?;
        z.push = secret.push;
        Ok(z)
    }

    /// All zones were loaded and saved again.
    pub(crate) fn up_to_date(&self) -> Result<()> {
        self.c().execute("INSERT OR REPLACE INTO kv(k, v) VALUES ('program', ?1)", [env!("CARGO_PKG_VERSION").as_bytes()])?;
        Ok(())
    }

    /// Forget a zone, keys included.
    pub fn forget(&self, zone: &ZoneId) -> Result<()> {
        self.written.lock().unwrap_or_else(|p| p.into_inner()).retain(|(z, _), _| z != zone);
        self.c().execute("DELETE FROM zones WHERE zone = ?1", [zone.to_string()])?;
        Ok(())
    }

    // ------------------------------------------------------------ files of this device

    pub fn files(&self, zone: &ZoneId) -> Result<HashMap<EntryId, Local>> {
        let c = self.c();
        let mut q = c.prepare("SELECT entry, path, size, hash, strip FROM files WHERE zone = ?1")?;
        let rows = q.query_map([zone.to_string()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, i64>(2)?, r.get::<_, Hash>(3)?, r.get::<_, bool>(4)?)))?;
        rows.map(|r| {
            let (entry, path, size, hash, strip) = r?;
            Ok((entry.parse().map_err(corrupt)?, Local { path: path_from(path)?, size: size as u64, hash, strip }))
        })
        .collect()
    }

    pub fn add_file(&self, zone: &ZoneId, entry: &EntryId, l: &Local) -> Result<()> {
        let values = params![zone.to_string(), entry.to_string(), path_bytes(&l.path), l.size as i64, l.hash, l.strip];
        self.c().execute("INSERT OR REPLACE INTO files(zone, entry, path, size, hash, strip) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", values)?;
        Ok(())
    }

    /// Previews go by themselves once no file has them any more. `mine`: of a file of this device.
    pub fn add_preview(&self, zone: &ZoneId, hash: &str, data: &[u8], mine: bool) -> Result<()> {
        let zone = zone.to_string();
        let mut c = self.c();
        let tx = c.transaction()?;
        tx.execute(
            "INSERT INTO previews(zone, hash, mine, data) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(zone, hash) DO UPDATE SET mine = max(mine, ?3)",
            params![zone, hash, mine, data],
        )?;
        // Others decide how many there are; the oldest make room.
        while tx.query_row("SELECT coalesce(sum(length(data)), 0) > ?2 FROM previews WHERE zone = ?1 AND NOT mine", params![zone, MAX_PREVIEWS], |r| r.get(0))? {
            tx.execute("DELETE FROM previews WHERE rowid IN (SELECT rowid FROM previews WHERE zone = ?1 AND NOT mine ORDER BY rowid LIMIT 100)", [&zone])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn preview(&self, zone: &ZoneId, hash: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.c().query_row("SELECT data FROM previews WHERE zone = ?1 AND hash = ?2", [&zone.to_string(), hash], |r| r.get(0)).optional()?)
    }

    pub fn remove_file(&self, zone: &ZoneId, entry: &EntryId) -> Result<()> {
        self.c().execute("DELETE FROM files WHERE zone = ?1 AND entry = ?2", [zone.to_string(), entry.to_string()])?;
        Ok(())
    }
}

/// The log only grows at its end; those that wait come and go.
fn ops(tx: &Transaction, zone: &str, log: &Log) -> Result<()> {
    let have: i64 = tx.query_row("SELECT count(nr) FROM ops WHERE zone = ?1", [zone], |r| r.get(0))?;
    let text = |op: &Op| serde_json::to_string(op).expect("plain data");
    let mut add = tx.prepare("INSERT INTO ops(zone, nr, op) VALUES (?1, ?2, ?3)")?;
    for (nr, (_, op)) in log.ops().enumerate().skip(have as usize) {
        add.execute(params![zone, nr as i64, text(op)])?;
    }
    tx.execute("DELETE FROM ops WHERE zone = ?1 AND nr IS NULL", [zone])?;
    for op in log.waiting() {
        add.execute(params![zone, None::<i64>, text(op)])?;
    }
    Ok(())
}

fn prune(tx: &Transaction, table: &str, column: &str, zone: &str, keep: impl Fn(&str) -> bool) -> Result<()> {
    let all: Vec<String> = tx.prepare(&format!("SELECT {column} FROM {table} WHERE zone = ?1"))?.query_map([zone], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?;
    for k in all.iter().filter(|k| !keep(k)) {
        tx.execute(&format!("DELETE FROM {table} WHERE zone = ?1 AND {column} = ?2"), [zone, k])?;
    }
    Ok(())
}

/// Nobody else on this computer needs to read it. SQLite gives its extra files the same rights.
pub(crate) fn private(p: &Path) -> std::io::Result<()> {
    let mut o = std::fs::File::options();
    o.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(p).map(|_| ())
}

/// File names on Linux are bytes, not always text.
#[cfg(unix)]
fn path_bytes(p: &Path) -> Vec<u8> {
    std::os::unix::ffi::OsStrExt::as_bytes(p.as_os_str()).to_vec()
}

#[cfg(unix)]
fn path_from(b: Vec<u8>) -> Result<PathBuf> {
    Ok(PathBuf::from(<std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(b)))
}

#[cfg(not(unix))]
fn path_bytes(p: &Path) -> Vec<u8> {
    p.to_string_lossy().into_owned().into_bytes()
}

#[cfg(not(unix))]
fn path_from(b: Vec<u8>) -> Result<PathBuf> {
    String::from_utf8(b).map(PathBuf::from).map_err(corrupt)
}
