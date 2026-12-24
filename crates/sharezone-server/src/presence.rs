//! Who is online, and who waits for whom. In memory only: after a restart devices reconnect
//! and say again whom they have news for.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use rusqlite::Connection;
use sharezone_proto::{DeviceId, Event, EventKind, PushPayload, ZoneId};

use crate::{AppState, events::Routed, push, util::now_ms};

/// A device isn't woken for its list more often than this.
const WAKE_EVERY_MS: i64 = 10 * 60 * 1000;

#[derive(Default)]
struct State {
    /// Open event streams per device.
    online: HashMap<DeviceId, u32>,
    /// `(zone, device with news)` -> the devices it has them for.
    waiting: HashMap<(ZoneId, DeviceId), HashSet<DeviceId>>,
    woken: HashMap<DeviceId, i64>,
}

#[derive(Clone, Default)]
pub struct Presence(Arc<Mutex<State>>);

/// Who is told, and about which zone.
type Told = (DeviceId, ZoneId);

/// Counts as online until dropped.
pub struct Online(Presence, DeviceId);

impl Drop for Online {
    fn drop(&mut self) {
        let mut s = self.0.0.lock().expect("lock");
        if let Some(n) = s.online.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                s.online.remove(&self.1);
            }
        }
    }
}

impl Presence {
    pub fn is_online(&self, device: &str) -> bool {
        self.0.lock().expect("lock").online.contains_key(device)
    }

    pub fn enter(&self, device: &str) -> Online {
        *self.0.lock().expect("lock").online.entry(device.into()).or_default() += 1;
        Online(self.clone(), device.into())
    }

    /// Returns those of `devices` that are online; the caller can try them now. It is still
    /// woken for them when they connect again, unless it leaves them out next time.
    pub fn set_waiting(&self, zone: ZoneId, holder: &str, devices: Vec<DeviceId>) -> Vec<DeviceId> {
        let mut s = self.0.lock().expect("lock");
        let online = devices.iter().filter(|d| s.online.contains_key(*d)).cloned().collect();
        if devices.is_empty() {
            s.waiting.remove(&(zone, holder.into()));
        } else {
            s.waiting.insert((zone, holder.into()), devices.into_iter().collect());
        }
        online
    }

    /// `device` can be reached now: whom to tell, with the zone. First those that are online
    /// themselves, then those that need a push. Each is due once; it asks again if it still
    /// doesn't reach the device.
    fn take_due(&self, device: &str, now: i64) -> (Vec<Told>, Vec<Told>) {
        let s = &mut *self.0.lock().expect("lock");
        s.woken.retain(|_, at| now - *at < WAKE_EVERY_MS);
        let (mut live, mut due) = (vec![], vec![]);
        for ((zone, holder), devices) in &mut s.waiting {
            let online = s.online.contains_key(holder);
            if !devices.contains(device) || (!online && s.woken.contains_key(holder)) {
                continue;
            }
            devices.remove(device);
            if online { &mut live } else { &mut due }.push((holder.clone(), *zone));
        }
        s.waiting.retain(|_, d| !d.is_empty());
        // One push per device is enough: it then goes through all of its zones.
        due.sort();
        due.dedup_by(|a, b| a.0 == b.0);
        s.woken.extend(due.iter().map(|(d, _)| (d.clone(), now)));
        (live, due)
    }
}

/// Whether others can reach a device that is online.
pub fn has_address(c: &Connection, device: &str) -> rusqlite::Result<bool> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM device_addrs WHERE device_id = ?1)", [device], |r| r.get(0))
}

/// `device` came online or published its address: once it has done both, tell the devices that
/// have news for it. Earlier they couldn't reach it.
pub async fn wake_waiting(st: &AppState, device: &str) {
    let id = device.to_string();
    let known = st.db.call(move |c| Ok(has_address(c, &id)?)).await;
    if !st.presence.is_online(device) || !known.unwrap_or(false) {
        return;
    }
    let (live, due) = st.presence.take_due(device, now_ms());
    for (holder, zone) in live {
        let user = st.db.call(move |c| Ok(c.query_row("SELECT user_id FROM devices WHERE id = ?1", [holder], |r| super::routes::uuid_at(r, 0))?)).await;
        if let Ok(user) = user {
            // Not stored; its apps then sync the zone, as for any news.
            let event = Event { cursor: 0, kind: EventKind::EntryAdded, zone_id: Some(zone), payload: serde_json::json!({}), at: now_ms() };
            st.hub.publish(vec![Routed { event, user_id: Some(user) }]);
        }
    }
    for (holder, zone) in due {
        if let Err(e) = push::wake(st, &holder, &PushPayload { kind: "list".into(), id: zone }).await {
            tracing::warn!("wake-up for a list failed: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn none() -> (Vec<Told>, Vec<Told>) {
        (vec![], vec![])
    }

    #[test]
    fn devices_with_news_are_woken_once() {
        let p = Presence::default();
        let (z, z2) = (Uuid::now_v7(), Uuid::now_v7());
        let online = p.enter("tablet");
        assert_eq!(p.set_waiting(z, "phone", vec!["pc".into(), "tablet".into()]), ["tablet"], "reachable right now");
        p.set_waiting(z, "phone", vec!["pc".into()]);
        p.set_waiting(z2, "phone", vec!["pc".into()]);
        assert_eq!(p.take_due("tablet", 0), none(), "it was reached");
        assert_eq!(p.take_due("pc", 0).1.len(), 1, "one push for both zones");
        assert_eq!(p.take_due("pc", 0), none());

        // Not again within ten minutes, but the wish isn't lost.
        p.set_waiting(z, "phone", vec!["pc".into()]);
        assert_eq!(p.take_due("pc", WAKE_EVERY_MS - 1), none());
        assert_eq!(p.take_due("pc", WAKE_EVERY_MS), (vec![], vec![("phone".to_string(), z)]));

        // A device that is online is told over its event stream, as often as needed.
        for _ in 0..2 {
            p.set_waiting(z, "tablet", vec!["pc".into()]);
            assert_eq!(p.take_due("pc", WAKE_EVERY_MS * 5), (vec![("tablet".to_string(), z)], vec![]));
        }
        p.set_waiting(z, "tablet", vec!["pc".into()]);
        // Two streams: online until both are closed.
        let second = p.enter("tablet");
        drop(online);
        assert!(p.is_online("tablet"));
        drop(second);
        assert!(!p.is_online("tablet"));
        assert_eq!(p.take_due("pc", WAKE_EVERY_MS * 5), (vec![], vec![("tablet".to_string(), z)]));
        // Nothing to wait for any more.
        p.set_waiting(z, "phone", vec!["pc".into()]);
        p.set_waiting(z, "phone", vec![]);
        assert_eq!(p.take_due("pc", WAKE_EVERY_MS * 9), none());
    }
}
