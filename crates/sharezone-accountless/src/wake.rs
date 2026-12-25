//! Waking a device that sleeps, usually a phone (docs/ACCOUNTLESS.md §7): members know each
//! other's address at a push service and send an encrypted knock straight there. The one who is
//! woken goes online, and the other finds it by its new presence.

use std::{collections::BTreeSet, sync::LazyLock, time::Duration};

use serde::{Deserialize, Serialize};
use sharezone_core::store::now_ms;
use sharezone_proto::{DeviceId, ZoneId, b64};
// Moves to the client's side once the server doesn't send any more.
use sharezone_server::push;

use crate::{
    Error, Result,
    log::State,
    notes::{Note, Signed},
    zone::Zone,
};

/// How old a knock may be, clocks that are off included.
const KNOCK_MS: i64 = 10 * 60 * 1000;
/// For the push service: after this, whoever knocked has given up.
const TTL: &str = "60";

/// A Web Push subscription, as UnifiedPush hands them out. It should be another one in each
/// zone: members of both could otherwise tell that it's the same device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Push {
    pub url: String,
    pub p256dh: String,
    pub auth: String,
}

impl Push {
    /// The address is someone else's choice, and this device is going to send something there:
    /// only over TLS, so that it can't be aimed at something in the home network, which has no
    /// certificate for it. `test`: also to this computer.
    pub(crate) fn check(&self, test: bool) -> Result<reqwest::Url> {
        let bad = || Error::Invalid("push address");
        let url = reqwest::Url::parse(&self.url).ok().filter(|_| self.url.len() <= 1000).ok_or_else(bad)?;
        let local = test && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
        if (url.scheme() != "https" && !local) || !url.username().is_empty() || url.password().is_some() {
            return Err(bad());
        }
        push::validate_keys(&self.p256dh, &self.auth).map_err(|_| bad())?;
        Ok(url)
    }
}

/// This device's own address, and who had already left when it was given to the zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Own {
    pub push: Push,
    pub gone: BTreeSet<DeviceId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Knock {
    at: i64,
    to: DeviceId,
}

impl Note for Knock {
    const KIND: &'static [u8] = b"sharezone/v2/knock\0";
}

impl Zone {
    /// Devices that were in the zone and aren't any more. They may know what was in the
    /// mailboxes back then.
    fn gone(&self) -> BTreeSet<DeviceId> {
        let here = self.log.state().devices();
        self.log.ops().filter_map(|(_, op)| op.key_op()).flat_map(|(_, sealed)| sealed.into_keys()).filter(|d| !here.contains(d)).collect()
    }

    /// Where this device can be woken; `None`: not at all. The others hear of it with the next
    /// presence.
    pub fn set_push(&mut self, push: Option<Push>) {
        let gone = self.gone();
        self.push = push.map(|push| Own { push, gone });
    }

    /// Someone who knows the push address has left the zone. They can't read anything with it,
    /// but wake this device; so it should get a new one and [`Zone::set_push`] that.
    pub fn push_is_outdated(&self) -> bool {
        self.push.as_ref().is_some_and(|p| !self.gone().is_subset(&p.gone))
    }

    pub(crate) fn knock(&self, to: &str) -> Vec<u8> {
        let k = Knock { at: now_ms(), to: to.into() };
        serde_json::to_vec(&Signed::new(&self.key, &self.log.zone, &k)).expect("plain data")
    }

    /// Something came in at the push address, decrypted already. Is it from someone in this zone
    /// who wants this device to go online now?
    pub fn knocked(&self, message: &[u8]) -> bool {
        knocked(message, &self.log.zone, &self.log.state(), &self.key.id())
    }
}

pub(crate) fn knocked(message: &[u8], zone: &ZoneId, now: &State, me: &str) -> bool {
    let Ok(s) = serde_json::from_slice::<Signed<Knock>>(message) else { return false };
    let from_here = now.devices().contains(&s.author);
    from_here && s.check(zone).is_some_and(|k| k.to == me && now_ms().abs_diff(k.at) < KNOCK_MS as u64)
}

/// Have the push service wake a device. Its address isn't mentioned in errors: whoever has it
/// can wake the device.
pub(crate) async fn send(to: &Push, knock: &[u8], test: bool) -> std::result::Result<(), String> {
    static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
        let b = reqwest::Client::builder().tls_backend_preconfigured(sharezone_core::api::tls_config()).timeout(Duration::from_secs(10));
        // Neither elsewhere, nor along with what this device told the last one.
        b.redirect(reqwest::redirect::Policy::none()).pool_max_idle_per_host(0).build().expect("plain client")
    });
    let url = to.check(test).map_err(|e| e.to_string())?;
    let key = |k: &str| b64::decode(k).map_err(|_| "bad push key".to_string());
    let body = push::encrypt(&key(&to.p256dh)?, &key(&to.auth)?, knock).map_err(|e| e.to_string())?;
    let r = HTTP.post(url).header("TTL", TTL).header("Urgency", "high").header("Content-Encoding", "aes128gcm").header("Content-Type", "application/octet-stream").body(body);
    let r = r.send().await.map_err(|_| "the push service can't be reached")?;
    if r.status().is_success() { Ok(()) } else { Err(format!("the push service said {}", r.status())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_to_send() {
        let key = "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
        let ok = |url: &str, test| Push { url: url.into(), p256dh: key.into(), auth: b64::encode(&[1; 16]) }.check(test).is_ok();
        assert!(ok("https://push.example.org/up123?up=1", false));
        for bad in ["http://push.example.org/x", "http://127.0.0.1/x", "http://192.0.2.1/x", "https://user@push.example.org/x", "https://a:b@push.example.org/", "file:///etc/passwd", "/x", ""] {
            assert!(!ok(bad, false), "{bad}");
        }
        assert!(ok("http://127.0.0.1:80/x", true) && !ok("http://192.0.2.1/x", true));
        assert!(!ok(&format!("https://push.example.org/{}", "x".repeat(1000)), false));
        let bad_key = Push { url: "https://push.example.org/".into(), p256dh: "AAAA".into(), auth: b64::encode(&[1; 16]) };
        assert!(bad_key.check(false).is_err());
    }
}
