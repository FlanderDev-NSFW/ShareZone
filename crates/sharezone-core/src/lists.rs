//! File lists kept on the devices (DESIGN.md §14), for servers that pass data on but don't
//! store it. Every device signs its own list and keeps those of the others; two devices that
//! are online together bring each other up to date ([`crate::Transfers`] does the talking).
//!
//! What the apps show still comes from the `remote_entries` cache, as with a server that
//! stores lists. This module fills it from the signed items instead.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{OptionalExtension, params};
use sharezone_crypto::{
    blob::{self, BlobKind},
    listing,
};
use sharezone_proto::{DeviceId, EntryId, ListBody, ListItem, UserId, ZoneId, ZoneRole, limits};

use crate::{
    Core, CoreResult, ZoneView,
    meta::EntryMeta,
    store::{CachedEntry, Store, StoreResult, now_ms, uuid},
};

/// More live items than this from one device aren't taken.
const MAX_ITEMS: i64 = 20_000;
const DAY_MS: i64 = 24 * 3600 * 1000;

/// Per device: the highest `seq` of its list that this device has.
pub type Have = BTreeMap<DeviceId, i64>;

fn parse(json: String) -> rusqlite::Result<ListItem> {
    serde_json::from_str(&json).map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}

impl Store {
    /// Take one verified item. Returns whether it changed anything: an item for an entry that
    /// was removed, is newer here, or belongs to another device doesn't.
    pub fn put_list_item(&self, zone: &ZoneId, item: &ListItem, expires_at: i64) -> StoreResult<bool> {
        let mut c = self.c();
        let tx = c.transaction()?;
        let (z, e) = (zone.to_string(), item.entry_id.to_string());
        let old: Option<(String, i64, bool)> = tx
            .query_row("SELECT source_device, seq, removed FROM list_items WHERE zone_id = ?1 AND entry_id = ?2", params![z, e], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        if old.is_some_and(|(source, seq, removed)| removed || source != item.source_device || seq >= item.seq) {
            return Ok(false);
        }
        tx.execute(
            "INSERT OR REPLACE INTO list_items(zone_id, entry_id, source_device, seq, removed, expires_at, item) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![z, e, item.source_device, item.seq, item.body.is_none(), expires_at, serde_json::to_string(item).expect("item serializes")],
        )?;
        if item.body.is_none() {
            tx.execute(
                "UPDATE remote_entries SET deleted = 1, meta = NULL, thumb = NULL WHERE zone_id = ?1 AND entry_id = ?2 AND source_device = ?3",
                params![z, e, item.source_device],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// This device has `source`'s list up to `seq`; `direct`: from `source` itself.
    pub fn advance_list(&self, zone: &ZoneId, source: &str, seq: i64, direct: bool) -> StoreResult<()> {
        self.c()
            .execute(
                "INSERT INTO list_cursors(zone_id, source_device, seq, direct_seq) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(zone_id, source_device) DO UPDATE SET seq = MAX(seq, excluded.seq), direct_seq = MAX(direct_seq, excluded.direct_seq)",
                params![zone.to_string(), source, seq, if direct { seq } else { 0 }],
            )
            .map(|_| ())
    }

    /// What this device tells `peer` it has. For `peer`'s own list only what came from `peer`
    /// itself counts.
    pub fn list_have(&self, zone: &ZoneId, peer: &str) -> StoreResult<Have> {
        let c = self.c();
        let mut q = c.prepare("SELECT source_device, CASE WHEN source_device = ?2 THEN direct_seq ELSE seq END FROM list_cursors WHERE zone_id = ?1")?;
        q.query_map(params![zone.to_string(), peer], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }

    /// The next items for a device that has `have`, in the order they must be sent: a list cut
    /// off in the middle is then still complete up to its last item.
    pub fn list_items_after(&self, zone: &ZoneId, have: &Have, limit: usize) -> StoreResult<Vec<ListItem>> {
        let c = self.c();
        let sources: Vec<String> = {
            let mut q = c.prepare("SELECT DISTINCT source_device FROM list_items WHERE zone_id = ?1 ORDER BY source_device")?;
            q.query_map([zone.to_string()], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        let mut out = vec![];
        let mut q = c.prepare(
            "SELECT item FROM list_items WHERE zone_id = ?1 AND source_device = ?2 AND seq > ?3 AND expires_at > ?4 ORDER BY seq LIMIT ?5",
        )?;
        for s in sources {
            if out.len() >= limit {
                break;
            }
            let after = have.get(&s).copied().unwrap_or(0);
            for i in q.query_map(params![zone.to_string(), s, after, now_ms(), (limit - out.len()) as i64], |r| parse(r.get(0)?))? {
                out.push(i?);
            }
        }
        Ok(out)
    }

    fn list_cursor(&self, zone: &ZoneId, source: &str) -> StoreResult<i64> {
        Ok(self
            .c()
            .query_row("SELECT seq FROM list_cursors WHERE zone_id = ?1 AND source_device = ?2", params![zone.to_string(), source], |r| r.get(0))
            .optional()?
            .unwrap_or(0))
    }

    /// Whether this device's own list has anything that `peer` doesn't have yet.
    pub fn has_news_for(&self, zone: &ZoneId, me: &str, peer: &str) -> StoreResult<bool> {
        let has = self.peer_has(zone, peer)?;
        self.c().query_row(
            "SELECT EXISTS(SELECT 1 FROM list_items WHERE zone_id = ?1 AND source_device = ?2 AND seq > ?3 AND expires_at > ?4)",
            params![zone.to_string(), me, has, now_ms()],
            |r| r.get(0),
        )
    }

    fn list_count(&self, zone: &ZoneId, source: &str) -> StoreResult<i64> {
        self.c().query_row("SELECT COUNT(*) FROM list_items WHERE zone_id = ?1 AND source_device = ?2", params![zone.to_string(), source], |r| r.get(0))
    }

    /// `peer` has this device's own list up to `seq`.
    pub fn set_peer_has(&self, zone: &ZoneId, peer: &str, seq: i64) -> StoreResult<()> {
        self.c()
            .execute(
                "INSERT INTO list_peers(zone_id, device_id, own_seq) VALUES (?1, ?2, ?3)
                 ON CONFLICT(zone_id, device_id) DO UPDATE SET own_seq = MAX(own_seq, excluded.own_seq)",
                params![zone.to_string(), peer, seq],
            )
            .map(|_| ())
    }

    pub fn peer_has(&self, zone: &ZoneId, peer: &str) -> StoreResult<i64> {
        Ok(self
            .c()
            .query_row("SELECT own_seq FROM list_peers WHERE zone_id = ?1 AND device_id = ?2", params![zone.to_string(), peer], |r| r.get(0))
            .optional()?
            .unwrap_or(0))
    }

    /// Items that aren't shown yet, or only with a problem such as a missing key.
    fn list_items_to_show(&self, zone: &ZoneId) -> StoreResult<Vec<(ListItem, i64)>> {
        let c = self.c();
        let mut q = c.prepare(
            "SELECT l.item, l.expires_at FROM list_items l
             LEFT JOIN remote_entries r ON r.zone_id = l.zone_id AND r.entry_id = l.entry_id
             WHERE l.zone_id = ?1 AND l.removed = 0 AND l.expires_at > ?2
               AND (r.entry_id IS NULL OR (r.source_device = l.source_device AND r.problem IS NOT NULL))",
        )?;
        q.query_map(params![zone.to_string(), now_ms()], |r| Ok((parse(r.get(0)?)?, r.get(1)?)))?.collect()
    }

    /// Files the server listed until it stopped storing lists: put them on this device's own.
    fn relist_published(&self, zone: &ZoneId) -> StoreResult<()> {
        self.c()
            .execute(
                "UPDATE publications SET state = 'pending' WHERE zone_id = ?1 AND state = 'published'
                   AND NOT EXISTS (SELECT 1 FROM list_items l WHERE l.zone_id = ?1 AND l.entry_id = publications.entry_id)
                   AND EXISTS (SELECT 1 FROM remote_entries r WHERE r.zone_id = ?1 AND r.entry_id = publications.entry_id AND r.deleted = 0 AND r.expires_at > ?2)",
                params![zone.to_string(), now_ms()],
            )
            .map(|_| ())
    }

    /// When an entry was shared, if this device already lists it.
    fn listed_at(&self, zone: &ZoneId, entry: &EntryId) -> StoreResult<Option<i64>> {
        self.c()
            .query_row("SELECT created_at FROM remote_entries WHERE zone_id = ?1 AND entry_id = ?2", params![zone.to_string(), entry.to_string()], |r| r.get(0))
            .optional()
    }

    /// Whether this device currently lists `entry` in `zone` as its own, so may send the file
    /// to someone in that zone who asks for it.
    pub fn lists_own(&self, zone: &ZoneId, entry: &EntryId, me: &str) -> StoreResult<bool> {
        self.c().query_row(
            "SELECT EXISTS(SELECT 1 FROM list_items WHERE zone_id = ?1 AND entry_id = ?2 AND source_device = ?3 AND removed = 0 AND expires_at > ?4)",
            params![zone.to_string(), entry.to_string(), me, now_ms()],
            |r| r.get(0),
        )
    }

    fn list_expiry(&self, zone: &ZoneId, entry: &EntryId) -> StoreResult<Option<i64>> {
        self.c()
            .query_row("SELECT expires_at FROM list_items WHERE zone_id = ?1 AND entry_id = ?2", params![zone.to_string(), entry.to_string()], |r| r.get(0))
            .optional()
    }

    /// The server stores lists (again): forget the devices' lists and publish there instead.
    pub fn leave_lists(&self, zone: &ZoneId, me: &str) -> StoreResult<bool> {
        let mut c = self.c();
        let z = zone.to_string();
        let used: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM list_cursors WHERE zone_id = ?1)", [&z], |r| r.get(0))?;
        if !used {
            return Ok(false);
        }
        let tx = c.transaction()?;
        let mine: Vec<EntryId> = {
            let mut q = tx.prepare("SELECT entry_id FROM list_items WHERE zone_id = ?1 AND source_device = ?2 AND removed = 0 AND expires_at > ?3")?;
            q.query_map(params![z, me, now_ms()], |r| uuid(r.get(0)?))?.collect::<rusqlite::Result<_>>()?
        };
        for e in mine {
            tx.execute("UPDATE publications SET state = 'pending' WHERE zone_id = ?1 AND entry_id = ?2 AND state = 'published'", params![z, e.to_string()])?;
        }
        for t in ["list_items", "list_cursors", "list_peers"] {
            tx.execute(&format!("DELETE FROM {t} WHERE zone_id = ?1"), [&z])?;
        }
        tx.execute("UPDATE zone_prefs SET entry_cursor = 0 WHERE zone_id = ?1", [&z])?;
        tx.commit()?;
        Ok(true)
    }
}

impl Core {
    /// Put this device's new files on its own list and mark removed ones.
    /// Returns `(published, deleted)`.
    pub fn update_own_list(&self, zone: &ZoneId, view: &ZoneView) -> CoreResult<(usize, usize)> {
        let me = self.me()?;
        if view.my_role(&me) < Some(ZoneRole::Member) {
            return Ok((0, 0));
        }
        let (s, source) = (self.store(), self.device_id());
        // Time-based, so that numbers aren't used twice after a backup was restored.
        let mut seq = s.list_cursor(zone, &source)?;
        let mut next = || {
            seq = now_ms().max(seq + 1);
            seq
        };
        let add = |item: ListItem| -> CoreResult<()> {
            let (seq, expires) = (item.seq, item.expires_at);
            s.put_list_item(zone, &listing::sign(self.device_key(), zone, item), expires)?;
            Ok(s.advance_list(zone, &source, seq, true)?)
        };
        s.relist_published(zone)?;
        let (mut published, mut deleted) = (0, 0);
        if let Some(key) = s.zone_key(zone, view.info.current_epoch)? {
            loop {
                let pending = s.pending_publications(zone, limits::MAX_ENTRIES_PER_BATCH as u32)?;
                if pending.is_empty() {
                    break;
                }
                for p in pending {
                    let (meta_ct, thumb_ct) = self.seal_entry(zone, &key, &p)?;
                    let created_at = s.listed_at(zone, &p.entry_id)?.unwrap_or_else(now_ms);
                    add(ListItem {
                        source_device: String::new(),
                        seq: next(),
                        entry_id: p.entry_id,
                        created_at,
                        expires_at: created_at + view.info.settings.expiry_days as i64 * DAY_MS,
                        body: Some(ListBody { epoch: key.epoch, meta_ct, thumb_ct }),
                        signature: vec![],
                    })?;
                    s.set_publication_state(&p.entry_id, "published")?;
                    published += 1;
                }
            }
        }
        for entry_id in s.pending_deletes(zone)? {
            // Without an own item the server had listed it: the others know it from there.
            let expires_at = s.list_expiry(zone, &entry_id)?.unwrap_or_else(|| now_ms() + 31 * DAY_MS);
            add(ListItem { source_device: String::new(), seq: next(), entry_id, created_at: now_ms(), expires_at, body: None, signature: vec![] })?;
            s.set_publication_state(&entry_id, "deleted")?;
            deleted += 1;
        }
        Ok((published, deleted))
    }

    /// Check and store items that `peer` sent. Returns how many were news. `refused` collects
    /// devices whose items were turned down: the rest of their list is skipped then, so that
    /// it's asked for again next time.
    pub fn take_list_items(&self, zone: &ZoneId, view: &ZoneView, peer: &str, items: &[ListItem], refused: &mut BTreeSet<DeviceId>) -> CoreResult<usize> {
        let (s, me, now) = (self.store(), self.device_id(), now_ms());
        let max_age = view.info.settings.expiry_days as i64 * DAY_MS;
        let mut may_share: BTreeMap<&str, bool> = BTreeMap::new();
        let mut news = 0;
        for i in items {
            if refused.contains(&i.source_device) {
                continue;
            }
            let allowed = match may_share.get(i.source_device.as_str()) {
                Some(a) => *a,
                None => {
                    let a = self.may_share(view, &i.source_device)? && s.list_count(zone, &i.source_device)? < MAX_ITEMS;
                    may_share.insert(&i.source_device, a);
                    a
                }
            };
            let fits = i.body.as_ref().is_none_or(|b| b.meta_ct.len() <= limits::MAX_META_CT && b.thumb_ct.as_ref().is_none_or(|t| t.len() <= limits::MAX_THUMB_CT));
            if !allowed || !fits || i.seq <= 0 || listing::verify(zone, i).is_err() {
                tracing::warn!(zone = %zone, source = i.source_device.get(..12).unwrap_or_default(), "not taking list items of this device");
                refused.insert(i.source_device.clone());
                continue;
            }
            // This device's own items come back only if its state is older than its list
            // (restored from a backup): go on after them, but trust the local files.
            if i.source_device != me {
                let expires = if i.body.is_none() { i.expires_at.min(now + 31 * DAY_MS) } else { i.expires_at.min(i.created_at.min(now) + max_age) };
                if expires > now && s.put_list_item(zone, i, expires)? {
                    news += 1;
                }
            }
            s.advance_list(zone, &i.source_device, i.seq, i.source_device == peer)?;
        }
        Ok(news)
    }

    fn may_share(&self, view: &ZoneView, device: &str) -> CoreResult<bool> {
        let user: Option<UserId> = self.store().trusted_device_user(device)?;
        Ok(user.is_some_and(|u| view.roster.role(&u) >= Some(ZoneRole::Member) && view.roster.admits_device(&u, device)))
    }

    /// Decrypt stored items into the cache the apps show. Items without a key are shown as such
    /// and tried again each time.
    pub fn show_lists(&self, zone: &ZoneId) -> CoreResult<usize> {
        let s = self.store();
        let mut n = 0;
        for (i, expires_at) in s.list_items_to_show(zone)? {
            let Some(b) = &i.body else { continue };
            let mut c = CachedEntry {
                zone_id: *zone,
                entry_id: i.entry_id,
                source_device: i.source_device.clone(),
                meta: None,
                thumb: None,
                created_at: i.created_at.min(now_ms()),
                expires_at,
                problem: None,
            };
            self.open_entry(&mut c, b.epoch, &b.meta_ct, b.thumb_ct.as_deref())?;
            s.upsert_remote(&c, i.seq, false)?;
            n += usize::from(c.problem.is_none());
        }
        Ok(n)
    }

    /// Decrypt an entry's details and preview into `c`, or say why that doesn't work.
    pub(crate) fn open_entry(&self, c: &mut CachedEntry, epoch: u32, meta_ct: &[u8], thumb_ct: Option<&[u8]>) -> CoreResult<()> {
        let Some(key) = self.store().zone_key(&c.zone_id, epoch)? else {
            c.problem = Some(format!("no key for epoch {epoch}"));
            return Ok(());
        };
        match blob::decrypt(&key, BlobKind::Meta, &c.zone_id, &c.entry_id, &c.source_device, meta_ct) {
            Ok(plain) => match EntryMeta::from_bytes(&plain) {
                Some(m) => c.meta = Some(m),
                None => c.problem = Some("unreadable metadata".into()),
            },
            Err(_) => c.problem = Some("decryption failed".into()),
        }
        if c.problem.is_none() {
            c.thumb = thumb_ct.and_then(|t| blob::decrypt(&key, BlobKind::Thumb, &c.zone_id, &c.entry_id, &c.source_device, t).ok());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn item(source: &str, seq: i64, entry: Uuid, removed: bool) -> ListItem {
        let body = (!removed).then(|| ListBody { epoch: 0, meta_ct: vec![1], thumb_ct: None });
        ListItem { source_device: source.into(), seq, entry_id: entry, created_at: 1, expires_at: i64::MAX, body, signature: vec![] }
    }

    #[test]
    fn items_are_kept_passed_on_and_removed() {
        let s = Store::in_memory().unwrap();
        let (z, later) = (Uuid::now_v7(), now_ms() + DAY_MS);
        let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        assert!(s.put_list_item(&z, &item("phone", 10, a, false), later).unwrap());
        assert!(s.put_list_item(&z, &item("phone", 11, b, false), later).unwrap());
        assert!(s.put_list_item(&z, &item("tablet", 5, c, false), later).unwrap());
        assert!(!s.put_list_item(&z, &item("phone", 10, a, false), later).unwrap(), "the same again");
        assert!(!s.put_list_item(&z, &item("tablet", 99, a, true), later).unwrap(), "only the source can remove its file");
        assert!(!s.put_list_item(&z, &item("tablet", 99, a, false), later).unwrap(), "or change it");

        let seqs = |have: &[(&str, i64)], n| {
            let have = have.iter().map(|(d, q)| (d.to_string(), *q)).collect();
            s.list_items_after(&z, &have, n).unwrap().iter().map(|i| i.seq).collect::<Vec<_>>()
        };
        assert_eq!(seqs(&[], 100), [10, 11, 5]);
        assert_eq!(seqs(&[], 1), [10], "cut off: complete up to the last one");
        assert_eq!(seqs(&[("phone", 10)], 100), [11, 5]);

        assert!(s.put_list_item(&z, &item("phone", 12, a, true), later).unwrap());
        assert!(!s.put_list_item(&z, &item("phone", 13, a, false), later).unwrap(), "removed stays removed");
        assert_eq!(seqs(&[("phone", 11), ("tablet", 5)], 100), [12], "the removal is passed on");
        // Expired ones are neither passed on nor kept.
        s.put_list_item(&z, &item("phone", 20, Uuid::now_v7(), false), now_ms() - 1).unwrap();
        assert_eq!(seqs(&[("phone", 12), ("tablet", 5)], 100), [] as [i64; 0]);
        s.prune().unwrap();
        assert_eq!(s.list_count(&z, "phone").unwrap(), 2);
    }

    #[test]
    fn what_a_third_device_passed_on_is_checked_with_the_source() {
        let s = Store::in_memory().unwrap();
        let z = Uuid::now_v7();
        s.advance_list(&z, "phone", 10, false).unwrap();
        assert_eq!(s.list_have(&z, "tablet").unwrap()["phone"], 10);
        assert_eq!(s.list_have(&z, "phone").unwrap()["phone"], 0, "ask the phone itself for all of it");
        s.advance_list(&z, "phone", 8, true).unwrap();
        assert_eq!(s.list_have(&z, "tablet").unwrap()["phone"], 10, "never backwards");
        assert_eq!(s.list_have(&z, "phone").unwrap()["phone"], 8);
        s.set_peer_has(&z, "tablet", 7).unwrap();
        s.set_peer_has(&z, "tablet", 3).unwrap();
        assert_eq!((s.peer_has(&z, "tablet").unwrap(), s.peer_has(&z, "phone").unwrap()), (7, 0));
    }
}
