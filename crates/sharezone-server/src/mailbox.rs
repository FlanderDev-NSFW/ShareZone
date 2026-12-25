//! The blind mailbox server: boxes of sealed items in memory, nothing else. A box's address is a
//! public key; whoever has the private key may put things in and read. The server can't tell who
//! that is, what the items are, or whether two boxes have to do with each other (other than by
//! who connects when, see docs/ACCOUNTLESS.md §8).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{
        DefaultBodyLimit, Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use sharezone_crypto::keys;
use sharezone_proto::{b64, mailbox::{NEWS, Named, Page, SIZES, WATCHING, Watch, now, request_bytes}};
use tokio::sync::{Notify, watch};

use crate::limits::Caller;

/// How far apart the clocks may be.
const CLOCK: u64 = 300;
/// Answers stay below about this size; the rest comes with the next request.
const PAGE: usize = 1 << 20;

#[derive(Debug, Clone)]
pub struct Limits {
    pub keep: Duration,
    pub box_bytes: usize,
    pub total_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { keep: Duration::from_secs(30 * 86400), box_bytes: 8 << 20, total_bytes: 512 << 20 }
    }
}

struct Item {
    seq: u64,
    at: Instant,
    hash: [u8; 32],
    data: Bytes,
}

#[derive(Default)]
struct Box_ {
    items: VecDeque<Item>,
    known: HashSet<[u8; 32]>,
    next: u64,
    bytes: usize,
}

#[derive(Default)]
struct Boxes {
    boxes: HashMap<[u8; 32], Box_>,
    bytes: usize,
}

impl Boxes {
    fn expire(&mut self, keep: Duration) {
        let mut freed = 0;
        self.boxes.retain(|_, b| {
            while b.items.front().is_some_and(|i| i.at.elapsed() >= keep) {
                let i = b.items.pop_front().expect("checked");
                b.known.remove(&i.hash);
                b.bytes -= i.data.len();
                freed += i.data.len();
            }
            !b.items.is_empty()
        });
        self.bytes -= freed;
    }
}

/// Says that something was put into one of the mailboxes a connection watches. Several at once
/// become one.
#[derive(Default)]
struct Bell {
    ring: Notify,
    news: Mutex<HashSet<[u8; 32]>>,
}

#[derive(Clone)]
pub struct Server {
    limits: Limits,
    /// Changes when the server starts, so that devices notice that the boxes are empty again.
    run: String,
    start: Instant,
    boxes: Arc<Mutex<Boxes>>,
    watched: Arc<Mutex<HashMap<[u8; 32], Vec<Weak<Bell>>>>>,
    closed: watch::Sender<bool>,
}

/// Mailboxes one connection can watch.
const MAX_WATCHED: usize = 64;
const PING: Duration = Duration::from_secs(30);

impl Server {
    pub fn new(limits: Limits) -> Server {
        Server { limits, run: hex::encode(rand::random::<[u8; 8]>()), start: Instant::now(), boxes: Default::default(), watched: Default::default(), closed: watch::Sender::new(false) }
    }

    /// To be nested at [`sharezone_proto::mailbox::PREFIX`].
    pub fn router(&self) -> Router {
        Router::new()
            .route("/box/{address}", get(read).post(put))
            .route("/live", get(live))
            // For devices, before they make a zone here: this is the right place.
            .route("/hello", get(async || "ShareZone"))
            .layer(DefaultBodyLimit::max(SIZES[SIZES.len() - 1]))
            .with_state(self.clone())
    }

    /// Everything the server has, for the tests that look for what it could know.
    pub fn dump(&self) -> Vec<(String, Vec<Bytes>)> {
        let b = self.boxes.lock().unwrap();
        b.boxes.iter().map(|(a, b)| (hex::encode(a), b.items.iter().map(|i| i.data.clone()).collect())).collect()
    }
}

#[derive(Deserialize)]
struct Since {
    #[serde(default)]
    since: u64,
}

fn check(method: &str, address: &str, since: u64, headers: &HeaderMap, body: &[u8]) -> Result<[u8; 32], StatusCode> {
    let get = |h: &str| headers.get(h).and_then(|v| v.to_str().ok()).ok_or(StatusCode::UNAUTHORIZED);
    let time: u64 = get("x-time")?.parse().map_err(|_| StatusCode::UNAUTHORIZED)?;
    let signature = b64::decode(get("x-signature")?).map_err(|_| StatusCode::UNAUTHORIZED)?;
    signed(method, address, since, time, body, &signature)
}

fn signed(method: &str, address: &str, since: u64, time: u64, body: &[u8], signature: &[u8]) -> Result<[u8; 32], StatusCode> {
    if now().abs_diff(time) > CLOCK {
        return Err(StatusCode::UNAUTHORIZED);
    }
    keys::verify(address, &request_bytes(method, address, since, time, body), signature).map_err(|_| StatusCode::UNAUTHORIZED)?;
    let mut raw = [0; 32];
    hex::decode_to_slice(address, &mut raw).map_err(|_| StatusCode::UNAUTHORIZED)?;
    Ok(raw)
}

async fn put(State(s): State<Server>, from: Option<Extension<Caller>>, Path(address): Path<String>, headers: HeaderMap, body: Bytes) -> Result<StatusCode, StatusCode> {
    let address = check("POST", &address, 0, &headers, &body)?;
    if !SIZES.contains(&body.len()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let hash: [u8; 32] = Sha256::digest(&body).into();
    let mut all = s.boxes.lock().unwrap();
    all.expire(s.limits.keep);
    let used = all.boxes.get(&address).map_or(0, |b| b.bytes);
    if all.boxes.get(&address).is_some_and(|b| b.known.contains(&hash)) {
        return Ok(StatusCode::OK);
    }
    // Full is full: nobody can push out what others put there.
    if used + body.len() > s.limits.box_bytes {
        return Err(StatusCode::INSUFFICIENT_STORAGE);
    }
    // Another mailbox wouldn't help.
    if all.bytes + body.len() > s.limits.total_bytes {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if from.is_some_and(|f| !f.leave(body.len())) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    all.bytes += body.len();
    let b = all.boxes.entry(address).or_default();
    // Goes by the time, so that it goes on where it was after a box was empty and forgotten.
    b.next = (b.next + 1).max(s.start.elapsed().as_micros() as u64);
    b.bytes += body.len();
    b.known.insert(hash);
    // Copied: a slice would keep the whole receive buffer alive.
    b.items.push_back(Item { seq: b.next, at: Instant::now(), hash, data: Bytes::copy_from_slice(&body) });
    drop(all);
    s.watched.lock().unwrap().get(&address).into_iter().flatten().filter_map(Weak::upgrade).for_each(|b| {
        b.news.lock().unwrap().insert(address);
        b.ring.notify_one();
    });
    Ok(StatusCode::CREATED)
}

async fn live(State(s): State<Server>, from: Option<Extension<Caller>>, ws: WebSocketUpgrade) -> Response {
    let stay = match from.map(|f| f.stay()) {
        Some(None) => return StatusCode::TOO_MANY_REQUESTS.into_response(),
        s => s,
    };
    ws.max_message_size(64 << 10).on_upgrade(move |socket| async move {
        let bell = Arc::new(Bell::default());
        let mut mine = HashSet::new();
        // However it ended: the other side is gone or did something wrong.
        let _ = s.stay(socket, &bell, &mut mine).await;
        s.watch(&bell, &mut mine, HashSet::new());
        drop(stay);
    })
}

impl Server {
    async fn stay(&self, mut socket: WebSocket, bell: &Arc<Bell>, mine: &mut HashSet<[u8; 32]>) -> Option<()> {
        let mut ping = tokio::time::interval(PING);
        let mut closed = self.closed.subscribe();
        loop {
            tokio::select! {
                m = tokio::time::timeout(PING * 3, socket.recv()) => match m.ok()??.ok()? {
                    Message::Text(t) => {
                        let list: Vec<Watch> = serde_json::from_str(&t).ok().filter(|l: &Vec<Watch>| l.len() <= MAX_WATCHED)?;
                        let list = list.iter().map(|w| signed("WATCH", &w.address, 0, w.time, b"", &w.signature)).collect::<Result<_, _>>().ok()?;
                        self.watch(bell, mine, list);
                        let full = {
                            let all = self.boxes.lock().unwrap();
                            mine.iter().filter(|a| all.boxes.contains_key(*a)).copied().collect()
                        };
                        socket.send(named(full)).await.ok()?;
                        socket.send(Message::Text(WATCHING.into())).await.ok()?;
                    }
                    Message::Close(_) => return None,
                    _ => {}
                },
                _ = async { closed.wait_for(|c| *c).await.map(|_| ()) } => return None,
                _ = bell.ring.notified() => {
                    let news = std::mem::take(&mut *bell.news.lock().unwrap());
                    socket.send(named(news)).await.ok()?;
                    socket.send(Message::Text(NEWS.into())).await.ok()?;
                }
                _ = ping.tick() => socket.send(Message::Ping(Bytes::new())).await.ok()?,
            }
        }
    }

    /// From now on `new` instead of `mine`.
    fn watch(&self, bell: &Arc<Bell>, mine: &mut HashSet<[u8; 32]>, new: HashSet<[u8; 32]>) {
        let me = Arc::downgrade(bell);
        let mut all = self.watched.lock().unwrap();
        for a in mine.difference(&new) {
            if let Some(v) = all.get_mut(a) {
                v.retain(|b| !b.ptr_eq(&me));
                if v.is_empty() {
                    all.remove(a);
                }
            }
        }
        for a in new.difference(mine) {
            all.entry(*a).or_default().push(me.clone());
        }
        *mine = new;
    }

    /// End all live connections, which outlive the listener.
    pub fn close(&self) {
        self.closed.send_replace(true);
    }

    /// Whether [`Server::close`] was called.
    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Mailboxes that someone watches, for the tests.
    pub fn watched(&self) -> usize {
        self.watched.lock().unwrap().len()
    }
}

fn named(addresses: HashSet<[u8; 32]>) -> Message {
    let n = Named { addresses: addresses.iter().map(hex::encode).collect() };
    Message::Text(serde_json::to_string(&n).expect("plain data").into())
}

async fn read(State(s): State<Server>, from: Option<Extension<Caller>>, Path(address): Path<String>, Query(q): Query<Since>, headers: HeaderMap) -> Result<Json<Page>, StatusCode> {
    let address = check("GET", &address, q.since, &headers, b"")?;
    let mut all = s.boxes.lock().unwrap();
    all.expire(s.limits.keep);
    let mut page = Page { run: s.run.clone(), items: vec![], next: q.since, more: false };
    let mut size = 0;
    for i in all.boxes.get(&address).iter().flat_map(|b| &b.items).filter(|i| i.seq > q.since) {
        if size > 0 && size + i.data.len() > PAGE {
            page.more = true;
            break;
        }
        size += i.data.len();
        page.items.push(b64::encode(&i.data));
        page.next = i.seq;
    }
    drop(all);
    if let Some(f) = from {
        f.answered(size);
    }
    Ok(Json(page))
}
