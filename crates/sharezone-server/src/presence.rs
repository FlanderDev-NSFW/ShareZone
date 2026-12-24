//! Who is online, and who waits for whom. In memory only: after a restart devices reconnect
//! and say again whom they have news for.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use sharezone_proto::{DeviceId, PushPayload, ZoneId};

use crate::{AppState, push, util::now_ms};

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

    /// `device` is online now: who to wake for it, with the zone. Each is due once; it asks
    /// again if it still doesn't reach the device.
    fn take_due(&self, device: &str, now: i64) -> Vec<(DeviceId, ZoneId)> {
        let s = &mut *self.0.lock().expect("lock");
        s.woken.retain(|_, at| now - *at < WAKE_EVERY_MS);
        let mut due = vec![];
        for ((zone, holder), devices) in &mut s.waiting {
            // One that is online itself gets in touch without a push.
            if !devices.contains(device) || s.online.contains_key(holder) || s.woken.contains_key(holder) {
                continue;
            }
            devices.remove(device);
            due.push((holder.clone(), *zone));
        }
        s.waiting.retain(|_, d| !d.is_empty());
        // One push per device is enough: it then goes through all of its zones.
        due.sort();
        due.dedup_by(|a, b| a.0 == b.0);
        s.woken.extend(due.iter().map(|(d, _)| (d.clone(), now)));
        due
    }
}

/// Wake the devices that have news for `device`, which just came online.
pub async fn wake_waiting(st: &AppState, device: &str) {
    for (holder, zone) in st.presence.take_due(device, now_ms()) {
        if let Err(e) = push::wake(st, &holder, &PushPayload { kind: "list".into(), id: zone }).await {
            tracing::warn!("wake-up for a list failed: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn devices_with_news_are_woken_once() {
        let p = Presence::default();
        let (z, z2) = (Uuid::now_v7(), Uuid::now_v7());
        let online = p.enter("tablet");
        assert_eq!(p.set_waiting(z, "phone", vec!["pc".into(), "tablet".into()]), ["tablet"], "reachable right now");
        p.set_waiting(z, "phone", vec!["pc".into()]);
        p.set_waiting(z2, "phone", vec!["pc".into()]);
        assert!(p.take_due("tablet", 0).is_empty(), "it was reached");
        assert_eq!(p.take_due("pc", 0).len(), 1, "one push for both zones");
        assert!(p.take_due("pc", 0).is_empty());

        // Not again within ten minutes, but the wish isn't lost.
        p.set_waiting(z, "phone", vec!["pc".into()]);
        assert!(p.take_due("pc", WAKE_EVERY_MS - 1).is_empty());
        assert_eq!(p.take_due("pc", WAKE_EVERY_MS), [("phone".to_string(), z)]);

        // A device that is online reaches the others by itself.
        p.set_waiting(z, "tablet", vec!["pc".into()]);
        assert!(p.take_due("pc", WAKE_EVERY_MS * 5).is_empty());
        // Two streams: online until both are closed.
        let second = p.enter("tablet");
        drop(online);
        assert!(p.is_online("tablet"));
        drop(second);
        assert!(!p.is_online("tablet"));
        assert_eq!(p.take_due("pc", WAKE_EVERY_MS * 5), [("tablet".to_string(), z)]);
        // Nothing to wait for any more.
        p.set_waiting(z, "phone", vec!["pc".into()]);
        p.set_waiting(z, "phone", vec![]);
        assert!(p.take_due("pc", WAKE_EVERY_MS * 9).is_empty());
    }
}
