//! What one network address may do, so that nobody can take up the whole server. Kept in memory
//! only, for as long as it matters, and never written to the log. What waits in the mailboxes
//! isn't connected with the address it came from: only how much came from there is counted.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Instant,
};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};

/// Requests at once, and how many more per second.
const REQUESTS: f64 = 1000.;
const REQUESTS_PER_SECOND: f64 = 20.;
/// This much of an answer counts as another request.
const ANSWER: usize = 64 << 10;
/// Live connections at the same time.
const LIVE: usize = 200;
/// More addresses than this are taken for one together.
const ADDRESSES: usize = 50_000;
const DAY: f64 = 86_400.;

/// Neighbours in IPv6 are usually the same connection: there are /56 or /64 for one household.
fn whose(ip: IpAddr) -> Option<IpAddr> {
    let ip = ip.to_canonical();
    let private = match ip {
        IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local(),
        IpAddr::V6(a) => a.is_loopback() || a.is_unique_local() || a.is_unicast_link_local(),
    };
    // From the own network, or somebody else's proxy that doesn't say who it is for.
    if private {
        return None;
    }
    Some(match ip {
        IpAddr::V6(a) => IpAddr::V6((u128::from(a) >> 72 << 72).into()),
        v4 => v4,
    })
}

struct Use {
    requests: f64,
    bytes: f64,
    at: Instant,
    live: usize,
}

pub struct Limiter {
    /// Bytes an address may leave at once; a tenth of it is added each day. As they are kept for
    /// 30 days, it never has more than four times this here. 0: as many as it likes.
    bytes: f64,
    header: Option<String>,
    all: Mutex<HashMap<IpAddr, Use>>,
}

impl Limiter {
    pub fn new(bytes: usize, header: Option<String>) -> Arc<Limiter> {
        Arc::new(Limiter { bytes: bytes as f64, header, all: Default::default() })
    }

    fn with<T>(&self, ip: IpAddr, now: Instant, f: impl FnOnce(&mut Use) -> T) -> T {
        let mut all = self.all.lock().unwrap();
        let later = |u: &Use| {
            let s = now.saturating_duration_since(u.at).as_secs_f64();
            ((u.requests + s * REQUESTS_PER_SECOND).min(REQUESTS), (u.bytes + s * self.bytes / 10. / DAY).min(self.bytes))
        };
        let mut ip = ip;
        if !all.contains_key(&ip) && all.len() >= ADDRESSES {
            all.retain(|_, u| u.live > 0 || later(u) != (REQUESTS, self.bytes));
            if all.len() >= ADDRESSES {
                ip = IpAddr::from([0; 4]);
            }
        }
        let u = all.entry(ip).or_insert(Use { requests: REQUESTS, bytes: self.bytes, at: now, live: 0 });
        (u.requests, u.bytes) = later(u);
        u.at = now;
        f(u)
    }
}

/// Where a request came from.
#[derive(Clone)]
pub struct Caller(Option<(Arc<Limiter>, IpAddr)>);

/// A live connection, for as long as this exists.
pub struct Stay(Caller);

impl Caller {
    fn take(&self, n: f64) -> bool {
        self.0.as_ref().is_none_or(|(l, ip)| {
            l.with(*ip, Instant::now(), |u| {
                let ok = u.requests >= 1.;
                if ok {
                    u.requests -= n;
                }
                ok
            })
        })
    }

    /// An answer of this size goes there.
    pub fn answered(&self, bytes: usize) {
        self.take((bytes / ANSWER) as f64);
    }

    /// Whether this much more may be left here.
    pub fn leave(&self, bytes: usize) -> bool {
        self.0.as_ref().is_none_or(|(l, ip)| {
            l.bytes == 0.
                || l.with(*ip, Instant::now(), |u| {
                    let ok = u.bytes >= bytes as f64;
                    if ok {
                        u.bytes -= bytes as f64;
                    }
                    ok
                })
        })
    }

    pub fn stay(&self) -> Option<Stay> {
        let ok = self.0.as_ref().is_none_or(|(l, ip)| {
            l.with(*ip, Instant::now(), |u| {
                let ok = u.live < LIVE;
                u.live += usize::from(ok);
                ok
            })
        });
        ok.then(|| Stay(self.clone()))
    }
}

impl Drop for Stay {
    fn drop(&mut self) {
        if let Some((l, ip)) = &self.0.0 {
            l.with(*ip, Instant::now(), |u| u.live = u.live.saturating_sub(1));
        }
    }
}

/// Before everything else.
pub async fn check(State(l): State<Arc<Limiter>>, mut r: Request, next: Next) -> Response {
    let ip = match &l.header {
        // The proxy in front says it.
        Some(h) => r.headers().get(h).and_then(|v| v.to_str().ok()?.trim().parse().ok()),
        None => r.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip()),
    };
    let caller = Caller(ip.and_then(whose).map(|ip| (l, ip)));
    if !caller.take(1.) {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    r.extensions_mut().insert(caller);
    next.run(r).await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn who_is_who() {
        for own in ["127.0.0.1", "172.20.1.7", "172.18.0.1", "10.1.1.1", "::1", "fd00::1", "fe80::1", "::ffff:10.0.0.1"] {
            assert_eq!(whose(ip(own)), None, "{own}");
        }
        assert_eq!(whose(ip("::ffff:203.0.113.5")), Some(ip("203.0.113.5")));
        assert_eq!(whose(ip("2001:db8:1:22ff:1::1")), whose(ip("2001:db8:1:2200::")));
        assert_ne!(whose(ip("2001:db8:1:2200::")), whose(ip("2001:db8:1:2300::")));
    }

    #[test]
    fn it_comes_back_with_time() {
        let l = Limiter::new(1000, None);
        let (a, t) = (ip("203.0.113.5"), Instant::now());
        l.with(a, t, |u| (u.requests, u.bytes) = (0., 0.));
        let after = |s| l.with(a, t + Duration::from_secs(s), |u| (u.requests, u.bytes));
        assert_eq!(after(10).0, 200.);
        assert!((after(86_400).1 - 100.).abs() < 0.01);
        assert_eq!(after(86_400 * 30), (REQUESTS, 1000.));
    }

    #[test]
    fn many_addresses() {
        let l = Limiter::new(1000, None);
        let t = Instant::now();
        let nth = |n: u32| IpAddr::from((0x5000_0000 + n).to_be_bytes());
        for n in 0..ADDRESSES as u32 {
            l.with(nth(n), t, |u| u.requests -= 1.);
        }
        l.with(nth(1 << 20), t, |u| u.requests -= 1.);
        l.with(nth(1 << 21), t, |u| assert_eq!(u.requests, REQUESTS - 1., "the rest shares one"));
        assert_eq!(l.all.lock().unwrap().len(), ADDRESSES + 1);
        // Who has used nothing for a while needn't be remembered.
        l.with(nth(1 << 21), t + Duration::from_secs(60), |_| ());
        assert_eq!(l.all.lock().unwrap().len(), 1);
    }
}
