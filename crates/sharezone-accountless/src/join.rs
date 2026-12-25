//! Adding a person, or another device of one's own, with a link or QR code
//! (docs/ACCOUNTLESS.md §6). Both sides meet in a mailbox that only the link leads to:
//!
//! 1. joiner → `Hello`: its device key and name. The inviter accepts one only.
//! 2. inviter → `Reveal`: a random number that the link had committed to.
//! 3. Both show a code made of all that. If it's the same, nobody sits in between: whoever had
//!    put their own key into the `Hello` couldn't have known the code when they had to.
//! 4. joiner → `Card`; the inviter's user confirms, the zone log gets the change and a new key.
//! 5. inviter → `Welcome`, sealed to the joiner's device: the zone key. The log is in the zone's
//!    own mailbox.
//!
//! For another device of one's own, `Welcome` also brings the links to the person's other zones.
//! They were sealed to a device whose code was compared, so nobody needs to compare any more.
//!
//! Someone who lost all devices and has their recovery phrase needs any member's help: instead
//! of 4, the inviter's user confirms, and the joiner gets the zone log (sealed), finds the
//! recovery key in it that the phrase opens, and signs in this device and the old ones out.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sharezone_crypto::{DeviceKey, sealed};
use sharezone_proto::{ZoneId, ZoneRole, b64};
use uuid::Uuid;

use crate::{
    Error, Result,
    live::Bell,
    log::{Action, Card, Log, Op, OpId, PersonId, VERSION},
    mailbox::{MAX_MESSAGE, Mailbox},
    zone::{Me, Zone},
};

const PREFIX: &str = "sharezone:join:";
const POLL: Duration = Duration::from_millis(100);
const SOON: Duration = Duration::from_millis(500);
const MAX_POLL: Duration = Duration::from_secs(15);
const ANYWAY: Duration = Duration::from_secs(300);

/// `Person` with the role they get, another device of the inviter, or someone who is in the zone
/// but has no device any more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Person(ZoneRole),
    Device,
    Recover,
}

/// What a link is for, as far as whoever opens it has to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Purpose {
    Person,
    Device,
    Recover,
}

impl Kind {
    fn purpose(self) -> Purpose {
        match self {
            Kind::Person(_) => Purpose::Person,
            Kind::Device => Purpose::Device,
            Kind::Recover => Purpose::Recover,
        }
    }
}

/// Waits until it's worth asking the server again: it says so itself if it can, otherwise
/// less and less often.
struct Pace {
    pause: Duration,
    bell: Option<Bell>,
}

impl Pace {
    fn new() -> Pace {
        Pace { pause: POLL, bell: None }
    }

    async fn wait(&mut self, mailbox: &Mailbox, until: Instant) {
        // The other side is often quick; a connection is only worth it if it isn't.
        if self.pause >= SOON {
            if self.bell.is_none() {
                self.bell = Bell::hang(mailbox).await.inspect_err(|e| tracing::debug!("waiting for the other side: {e}")).ok();
                if self.bell.is_some() {
                    return; // something may have come before that
                }
            }
            if let Some(b) = &mut self.bell {
                let left = until.saturating_duration_since(Instant::now());
                match tokio::time::timeout(left.min(ANYWAY), b.ring()).await {
                    Ok(Ok(())) | Err(_) => return,
                    Ok(Err(_)) => self.bell = None,
                }
            }
        }
        tokio::time::sleep(self.pause.min(until.saturating_duration_since(Instant::now()))).await;
        self.pause = self.pause.mul_f32(1.3).min(MAX_POLL);
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Link {
    pub server: String,
    pub purpose: Purpose,
    /// The rules of the zone ([`crate::log::VERSION`]). A later version may also join in a
    /// different way: whoever doesn't know it needn't begin.
    version: u8,
    zone: ZoneId,
    secret: [u8; 16],
    commit: [u8; 16],
}

impl std::fmt::Display for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let raw = [&[(self.purpose as u8 + 1) | ((self.version - 1) << 4)], self.zone.as_bytes().as_slice(), &self.secret, &self.commit, self.server.as_bytes()].concat();
        write!(f, "{PREFIX}{}", b64::encode(&raw))
    }
}

impl std::str::FromStr for Link {
    type Err = Error;
    fn from_str(s: &str) -> Result<Link> {
        let bad = || Error::Invalid("link");
        // People copy more than the link.
        let start = s.find(PREFIX).ok_or_else(bad)? + PREFIX.len();
        let link = s[start..].split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')).next().expect("at least one");
        let raw = b64::decode(link).map_err(|_| bad())?;
        if raw.len() < 50 {
            return Err(bad());
        }
        let version = (raw[0] >> 4) + 1;
        let purpose = match raw[0] & 15 {
            _ if u32::from(version) > VERSION => return Err(Error::Outdated),
            1 => Purpose::Person,
            2 => Purpose::Device,
            3 => Purpose::Recover,
            0 => return Err(bad()),
            _ => return Err(Error::Outdated),
        };
        let part = |i: usize| <[u8; 16]>::try_from(&raw[i..i + 16]).expect("16 bytes");
        let server = String::from_utf8(raw[49..].to_vec()).map_err(|_| bad())?;
        if !server.starts_with("https://") && !server.starts_with("http://") {
            return Err(bad());
        }
        Ok(Link { server, purpose, version, zone: Uuid::from_bytes(part(1)), secret: part(17), commit: part(33) })
    }
}

impl Link {
    pub fn zone(&self) -> ZoneId {
        self.zone
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub device: String,
    /// The person's name. Empty if they are in the zone already.
    pub who: String,
    /// The device's name.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Reveal {
    #[serde(with = "b64")]
    nonce: Vec<u8>,
    genesis: OpId,
    purpose: u8,
    /// Set if this is about another device of theirs.
    person: Option<PersonId>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Message {
    Hello(Hello),
    Reveal(Reveal),
    Card {
        card: Card,
        #[serde(with = "b64")]
        vouched: Vec<u8>,
    },
    /// Part `nr` of `of` of the zone log.
    Log {
        nr: usize,
        of: usize,
        #[serde(with = "b64")]
        sealed: Vec<u8>,
    },
    /// What the recovery key did; empty if the phrase isn't anyone's here.
    Recovered { ops: Vec<Op> },
    Welcome {
        #[serde(with = "b64")]
        sealed: Vec<u8>,
    },
    /// The inviter's user said no.
    Declined,
}

#[derive(Serialize, Deserialize)]
struct Welcome {
    genesis: Op,
    #[serde(with = "b64")]
    key: Vec<u8>,
    #[serde(default)]
    extra: Option<Extra>,
}

/// For another device of the same person.
#[derive(Clone, Serialize, Deserialize)]
pub struct Extra {
    pub name: String,
    pub phrase: String,
    /// To their other zones ([`Purpose::Device`]).
    pub links: Vec<String>,
}

fn commit(zone: &ZoneId, r: &Reveal) -> [u8; 16] {
    let h = Sha256::digest([b"sharezone/v2/link\0".as_slice(), zone.as_bytes(), &serde_json::to_vec(r).expect("plain data")].concat());
    h[..16].try_into().expect("16 bytes")
}

fn code(zone: &ZoneId, hello: &Hello, reveal: &Reveal) -> String {
    let h = Sha256::digest([b"sharezone/v2/code\0".as_slice(), zone.as_bytes(), &serde_json::to_vec(&(hello, reveal)).expect("plain data")].concat());
    format!("{:06}", u64::from_be_bytes(h[..8].try_into().expect("8 bytes")) % 1_000_000)
}

fn rendezvous(link: &Link) -> Mailbox {
    Mailbox::new(&link.server, &[b"join".as_slice(), &link.secret].concat())
}

fn log_context(zone: &ZoneId) -> Vec<u8> {
    [b"sharezone/v2/recovery-log\0".as_slice(), zone.as_bytes()].concat()
}

fn context(zone: &ZoneId) -> Vec<u8> {
    [b"sharezone/v2/welcome\0".as_slice(), zone.as_bytes()].concat()
}

/// The inviter's side.
pub struct Invite {
    pub link: Link,
    kind: Kind,
    reveal: Reveal,
    mailbox: Mailbox,
    until: Instant,
    hello: Option<Hello>,
    card: Option<(Card, Vec<u8>)>,
    recovered: Option<Vec<Op>>,
    log_sent: bool,
}

impl Invite {
    pub fn new(zone: &Zone, kind: Kind, valid: Duration) -> Result<Invite> {
        let (_, me) = zone.log.member_of(&zone.key.id()).ok_or(Error::NotAllowed)?;
        if matches!(kind, Kind::Person(_)) && me.role != ZoneRole::Owner {
            return Err(Error::NotAllowed);
        }
        if zone.is_outdated() {
            return Err(Error::Outdated);
        }
        let version = u8::try_from(zone.log.version()).ok().filter(|v| *v <= 16).ok_or(Error::Outdated)?;
        let person = (kind == Kind::Device).then_some(me.person);
        let purpose = kind.purpose();
        let reveal = Reveal { nonce: rand::random::<[u8; 32]>().to_vec(), genesis: zone.log.root().clone(), purpose: purpose as u8, person };
        let link = Link { server: zone.server.clone(), purpose, version, zone: zone.log.zone, secret: rand::random(), commit: commit(&zone.log.zone, &reveal) };
        Ok(Invite { mailbox: rendezvous(&link), link, kind, reveal, until: Instant::now() + valid, hello: None, card: None, recovered: None, log_sent: false })
    }

    async fn poll(&mut self) -> Result<()> {
        if Instant::now() > self.until {
            return Err(Error::TimedOut);
        }
        for m in self.mailbox.read::<Message>().await?.0 {
            match m {
                Message::Hello(h) => match &self.hello {
                    Some(first) if *first != h => return Err(Error::LinkUsedTwice),
                    _ => self.hello = Some(h),
                },
                Message::Card { card, vouched } if self.card.is_none() => self.card = Some((card, vouched)),
                Message::Recovered { ops } if self.log_sent && self.recovered.is_none() => self.recovered = Some(ops),
                _ => {}
            }
        }
        Ok(())
    }

    /// Waits for someone to open the link. Returns their name and the code to compare. Can be
    /// dropped and called again.
    pub async fn wait(&mut self) -> Result<(Hello, String)> {
        let mut pace = Pace::new();
        while self.hello.is_none() {
            self.poll().await?;
            if self.hello.is_none() {
                pace.wait(&self.mailbox, self.until).await;
            }
        }
        // Not before: with this number, one could look for a key that gives a wanted code.
        self.mailbox.put(&Message::Reveal(self.reveal.clone())).await?;
        let hello = self.hello.as_ref().expect("waited");
        Ok((hello.clone(), code(&self.link.zone, hello, &self.reveal)))
    }

    /// The user says the codes are the same. Waits until the joiner has sent everything, which
    /// takes a moment longer than the code; for a recovery, they need the zone's log for it.
    pub async fn ready(&mut self, log: &Log) -> Result<()> {
        if self.kind == Kind::Recover && !self.log_sent {
            self.send_log(log).await?;
            self.log_sent = true;
        }
        let mut pace = Pace::new();
        while self.card.is_none() && self.recovered.is_none() {
            self.poll().await?;
            if self.card.is_none() && self.recovered.is_none() {
                pace.wait(&self.mailbox, self.until).await;
            }
        }
        Ok(())
    }

    async fn send_log(&self, log: &Log) -> Result<()> {
        let to = &self.hello.as_ref().ok_or(Error::Invalid("nobody has opened the link"))?.device;
        let ops = serde_json::to_vec(&log.ops().map(|(_, op)| op).collect::<Vec<_>>()).expect("plain data");
        let parts: Vec<&[u8]> = ops.chunks(MAX_MESSAGE / 2).collect();
        for (nr, part) in parts.iter().enumerate() {
            let sealed = sealed::seal(to, &log_context(&self.link.zone), part)?;
            self.mailbox.put(&Message::Log { nr, of: parts.len(), sealed }).await?;
        }
        Ok(())
    }

    /// The codes differ, or it's someone else.
    pub async fn decline(self) -> Result<()> {
        self.mailbox.put(&Message::Declined).await
    }

    /// Let them in. `extra`: for another device of this person.
    pub async fn confirm(mut self, zone: &mut Zone, extra: Option<Extra>) -> Result<OpId> {
        self.ready(&zone.log).await?;
        self.poll().await?;
        let id = match self.kind {
            Kind::Recover => self.recover(zone).await?,
            _ => self.admit(zone).await?,
        };
        zone.sync().await?;
        let (_, key) = zone.current().ok_or(Error::Invalid("no zone key"))?;
        let genesis = zone.log.get(zone.log.root()).expect("always there").clone();
        let extra = extra.filter(|_| self.kind == Kind::Device);
        let welcome = serde_json::to_vec(&Welcome { genesis, key: key.to_vec(), extra }).expect("plain data");
        let hello = self.hello.as_ref().expect("waited");
        self.mailbox.put(&Message::Welcome { sealed: sealed::seal(&hello.device, &context(&self.link.zone), &welcome)? }).await?;
        Ok(id)
    }

    /// The zone log decides whether what the joiner sent counts.
    async fn recover(&mut self, zone: &mut Zone) -> Result<OpId> {
        let ops = self.recovered.take().ok_or(Error::Invalid("nothing to confirm"))?;
        if ops.is_empty() {
            return Err(Error::WrongPhrase);
        }
        let mut log = zone.log.clone();
        for op in ops {
            log.add(op)?;
        }
        if log.member_of(&zone.key.id()).is_none() {
            self.mailbox.put(&Message::Declined).await?;
            return Err(Error::Transfer("These recovery words are your own, and they would take this device out. To add a device while you still have this one, use a link for a device of yours.".into()));
        }
        zone.log = log;
        let device = &self.hello.as_ref().expect("waited").device;
        zone.log.member_of(device).map(|(id, _)| id).ok_or(Error::NotAllowed)
    }

    async fn admit(&mut self, zone: &mut Zone) -> Result<OpId> {
        let (card, vouched) = self.card.take().expect("waited");
        let hello = self.hello.as_ref().expect("waited");
        // The code was about this device and name.
        if card.device != hello.device || card.name != hello.name || card.who != hello.who {
            return Err(Error::Invalid("card"));
        }
        zone.sync().await?;
        match self.kind {
            Kind::Person(role) => zone.admit(role, card, vouched),
            Kind::Device => zone.add_own_device(card),
            Kind::Recover => Err(Error::Invalid("card")),
        }
    }
}

/// What [`come_back`] did.
pub struct Back {
    pub device: DeviceKey,
    pub ops: Vec<Op>,
}

/// The words let `device` in and all others of the person out.
pub fn come_back(log: &mut Log, phrase: &DeviceKey, device: &DeviceKey, name: &str) -> Result<Back> {
    let (member, key) = log.find_recovery(phrase).ok_or(Error::WrongPhrase)?;
    let now = log.state().members.get(&member).ok_or(Error::NotAllowed)?.clone();
    let mut new = vec![];
    // The others first. Otherwise they could still remove the new one as if they knew nothing
    // of their own removal. Those that are out already, too: they could make up words that seem
    // older than that, and whoever removed them may have been a thief.
    for device in log.all_devices(&member) {
        new.push(log.act(&key, Action::RemoveDevice { member: member.clone(), device })?);
    }
    let card = Card::new(&log.zone, &now.person, device, name);
    new.push(log.act(&key, Action::AddDevice { member: member.clone(), card })?);
    let me = device.id();
    // Whoever has other words isn't trusted any more, unless these came from there.
    for other in now.words.iter().filter(|w| **w != key.id() && !log.relies(&me, w)).cloned().collect::<Vec<_>>() {
        new.push(log.act(device, Action::Refuse { member: member.clone(), key: other })?);
    }
    // Said again, so that it doesn't matter what the old devices say about these words.
    let again = log.words(&member).get(&key.id()).map(|w| w.words.clone());
    if let Some(words) = again {
        new.push(log.act(device, Action::Words { member, words, told: BTreeMap::new() })?);
    }
    let ops = new.iter().map(|id| log.get(id).expect("just made").clone()).collect();
    Ok(Back { device: DeviceKey::from_seed(&device.seed()), ops })
}

/// The joiner's side.
pub struct Join {
    link: Link,
    me: Me,
    phrase: Option<DeviceKey>,
    log: BTreeMap<usize, Vec<u8>>,
    parts: usize,
    recovered: bool,
    key: DeviceKey,
    mailbox: Mailbox,
    hello: Hello,
    reveal: Option<Reveal>,
    welcome: Vec<Vec<u8>>,
    until: Instant,
}

impl Join {
    /// `phrase`: the recovery phrase's key pair, for a link of [`Purpose::Recover`]. For another
    /// device of one's own, only `me.device` matters; the rest comes with [`Joined`].
    pub async fn start(link: &Link, me: &Me, phrase: Option<DeviceKey>, patience: Duration) -> Result<Join> {
        if (link.purpose == Purpose::Recover) != phrase.is_some() {
            return Err(Error::Invalid("this link is for something else"));
        }
        let key = DeviceKey::generate();
        let who = if link.purpose == Purpose::Person { me.name.clone() } else { String::new() };
        let hello = Hello { device: key.id(), who, name: me.device.clone() };
        let mailbox = rendezvous(link);
        mailbox.put(&Message::Hello(hello.clone())).await?;
        Ok(Join { link: link.clone(), me: me.clone(), phrase, log: BTreeMap::new(), parts: 0, recovered: false, key, mailbox, hello, reveal: None, welcome: vec![], until: Instant::now() + patience })
    }

    async fn poll(&mut self) -> Result<()> {
        if Instant::now() > self.until {
            return Err(Error::TimedOut);
        }
        for m in self.mailbox.read::<Message>().await?.0 {
            match m {
                Message::Hello(h) if h != self.hello => return Err(Error::LinkUsedTwice),
                // Only what the link had committed to.
                Message::Reveal(r) if commit(&self.link.zone, &r) == self.link.commit => self.reveal = Some(r),
                Message::Welcome { sealed } => self.welcome.push(sealed),
                Message::Declined => return Err(Error::Declined),
                Message::Log { nr, of, sealed } if of <= 1000 && nr < of => {
                    if let Ok(part) = sealed::open(&self.key, &log_context(&self.link.zone), &sealed) {
                        self.parts = of;
                        self.log.insert(nr, part.to_vec());
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The code to compare.
    pub async fn code(&mut self) -> Result<String> {
        let mut pace = Pace::new();
        while self.reveal.is_none() {
            self.poll().await?;
            if self.reveal.is_none() {
                pace.wait(&self.mailbox, self.until).await;
            }
        }
        let reveal = self.reveal.as_ref().expect("waited");
        let zone = &self.link.zone;
        if reveal.purpose != self.link.purpose as u8 {
            return Err(Error::Invalid("link"));
        }
        let card = match (self.link.purpose, &reveal.person) {
            (Purpose::Device, Some(p)) => Some((Card::new(zone, p, &self.key, &self.hello.name), vec![])),
            (Purpose::Person, None) => Some(Card::first(zone, &self.me.phrase, &self.key, &self.hello.who, &self.hello.name)?),
            (Purpose::Recover, None) => None,
            _ => return Err(Error::Invalid("link")),
        };
        if let Some((card, vouched)) = card {
            self.mailbox.put(&Message::Card { card, vouched }).await?;
        }
        Ok(code(zone, &self.hello, reveal))
    }

    /// The phrase opens the recovery key; that signs in this device and the others out.
    async fn recover(&mut self) -> Result<()> {
        let raw: Vec<u8> = self.log.values().flatten().copied().collect();
        let r = self.recovery_ops(&raw);
        let ops = r.as_ref().map(Clone::clone).unwrap_or_default();
        self.mailbox.put(&Message::Recovered { ops }).await?;
        self.recovered = true;
        r.map(|_| ())
    }

    fn recovery_ops(&self, raw: &[u8]) -> Result<Vec<Op>> {
        let mut ops = serde_json::from_slice::<Vec<Op>>(raw).map_err(|_| Error::Invalid("zone log"))?.into_iter();
        let mut log = Log::from_genesis(ops.next().ok_or(Error::Invalid("zone log"))?)?;
        if log.zone != self.link.zone || Some(log.root()) != self.reveal.as_ref().map(|r| &r.genesis) {
            return Err(Error::Invalid("another zone"));
        }
        for op in ops {
            log.add(op)?;
        }
        let phrase = self.phrase.as_ref().ok_or(Error::WrongPhrase)?;
        Ok(come_back(&mut log, phrase, &self.key, &self.hello.name)?.ops)
    }

    /// Waits for the inviter's yes.
    pub async fn finish(mut self) -> Result<Joined> {
        let mut pace = Pace::new();
        loop {
            self.poll().await?;
            if self.phrase.is_some() && !self.recovered && self.parts > 0 && self.log.len() == self.parts {
                self.recover().await?;
                pace = Pace::new();
            }
            for sealed in std::mem::take(&mut self.welcome) {
                if let Ok(plain) = sealed::open(&self.key, &context(&self.link.zone), &sealed)
                    && let Ok(w) = serde_json::from_slice::<Welcome>(&plain)
                {
                    return self.enter(w).await;
                }
            }
            pace.wait(&self.mailbox, self.until).await;
        }
    }

    async fn enter(self, w: Welcome) -> Result<Joined> {
        let log = Log::from_genesis(w.genesis)?;
        // The zone the link was for, not just one that someone calls the same.
        if log.zone != self.link.zone || Some(log.root()) != self.reveal.as_ref().map(|r| &r.genesis) {
            return Err(Error::Invalid("another zone"));
        }
        let me = self.key.id();
        let mut zone = Zone::new(&self.link.server, self.key, log);
        zone.learn(w.key.try_into().map_err(|_| Error::Invalid("zone key"))?);
        zone.sync().await?;
        if zone.log.member_of(&me).is_none() || zone.current().is_none() {
            return Err(Error::NotAllowed);
        }
        let extra = w.extra.filter(|_| self.link.purpose == Purpose::Device);
        let links = extra.iter().flat_map(|e| &e.links).filter_map(|l| l.parse().ok()).filter(|l: &Link| l.purpose == Purpose::Device).collect();
        let me = match extra {
            Some(e) => Me { name: e.name, phrase: e.phrase, ..self.me },
            None => self.me,
        };
        Ok(Joined { zone, me, links })
    }
}

/// What came of it. `me` and `links`: when linking another device, what the first one knows.
pub struct Joined {
    pub zone: Zone,
    pub me: Me,
    /// Links to this person's other zones; no code needs comparing for them.
    pub links: Vec<Link>,
}
