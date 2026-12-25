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

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sharezone_crypto::{DeviceKey, sealed};
use sharezone_proto::{ZoneId, ZoneRole, b64};
use uuid::Uuid;

use crate::{
    Error, Result,
    log::{Card, Log, Op, OpId, PersonId},
    mailbox::Mailbox,
    zone::Zone,
};

const PREFIX: &str = "sharezone:join:";
const POLL: Duration = Duration::from_millis(100);

/// `Person` with the role they get, or another device of the inviter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Person(ZoneRole),
    Device,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Link {
    pub server: String,
    zone: ZoneId,
    secret: [u8; 16],
    commit: [u8; 16],
}

impl std::fmt::Display for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let raw = [&[1u8], self.zone.as_bytes().as_slice(), &self.secret, &self.commit, self.server.as_bytes()].concat();
        write!(f, "{PREFIX}{}", b64::encode(&raw))
    }
}

impl std::str::FromStr for Link {
    type Err = Error;
    fn from_str(s: &str) -> Result<Link> {
        let bad = || Error::Invalid("link");
        let raw = b64::decode(s.trim().strip_prefix(PREFIX).ok_or_else(bad)?).map_err(|_| bad())?;
        if raw.len() < 50 || raw[0] != 1 {
            return Err(bad());
        }
        let part = |i: usize| <[u8; 16]>::try_from(&raw[i..i + 16]).expect("16 bytes");
        let server = String::from_utf8(raw[49..].to_vec()).map_err(|_| bad())?;
        if !server.starts_with("https://") && !server.starts_with("http://") {
            return Err(bad());
        }
        Ok(Link { server, zone: Uuid::from_bytes(part(1)), secret: part(17), commit: part(33) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub device: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Reveal {
    #[serde(with = "b64")]
    nonce: Vec<u8>,
    genesis: OpId,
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
    Welcome {
        #[serde(with = "b64")]
        sealed: Vec<u8>,
    },
}

#[derive(Serialize, Deserialize)]
struct Welcome {
    genesis: Op,
    #[serde(with = "b64")]
    key: Vec<u8>,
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
}

impl Invite {
    pub fn new(zone: &Zone, kind: Kind, valid: Duration) -> Result<Invite> {
        let (_, me) = zone.log.member_of(&zone.key.id()).ok_or(Error::NotAllowed)?;
        if matches!(kind, Kind::Person(_)) && me.role != ZoneRole::Owner {
            return Err(Error::NotAllowed);
        }
        let person = (kind == Kind::Device).then_some(me.person);
        let reveal = Reveal { nonce: rand::random::<[u8; 32]>().to_vec(), genesis: zone.log.root().clone(), person };
        let link = Link { server: zone.server.clone(), zone: zone.log.zone, secret: rand::random(), commit: commit(&zone.log.zone, &reveal) };
        Ok(Invite { mailbox: rendezvous(&link), link, kind, reveal, until: Instant::now() + valid, hello: None, card: None })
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
                _ => {}
            }
        }
        Ok(())
    }

    /// Waits for someone to open the link. Returns their name and the code to compare.
    pub async fn wait(&mut self) -> Result<(String, String)> {
        while self.hello.is_none() {
            self.poll().await?;
            tokio::time::sleep(POLL).await;
        }
        // Not before: with this number, one could look for a key that gives a wanted code.
        self.mailbox.put(&Message::Reveal(self.reveal.clone())).await?;
        let hello = self.hello.as_ref().expect("waited");
        Ok((hello.name.clone(), code(&self.link.zone, hello, &self.reveal)))
    }

    /// Waits until the joiner has sent everything, which takes a moment longer than the code.
    pub async fn ready(&mut self) -> Result<()> {
        while self.card.is_none() {
            self.poll().await?;
            tokio::time::sleep(POLL).await;
        }
        Ok(())
    }

    /// The user says the codes are the same: let them in.
    pub async fn confirm(mut self, zone: &mut Zone) -> Result<OpId> {
        self.ready().await?;
        self.poll().await?;
        let (card, vouched) = self.card.take().expect("waited");
        let hello = self.hello.as_ref().expect("waited");
        // The code was about this device and name.
        if card.device != hello.device || card.name != hello.name {
            return Err(Error::Invalid("card"));
        }
        zone.sync().await?;
        let id = match self.kind {
            Kind::Person(role) => zone.admit(role, card, vouched)?,
            Kind::Device => zone.add_own_device(card)?,
        };
        zone.sync().await?;
        let (_, key) = zone.current().ok_or(Error::Invalid("no zone key"))?;
        let genesis = zone.log.get(zone.log.root()).expect("always there").clone();
        let welcome = serde_json::to_vec(&Welcome { genesis, key: key.to_vec() }).expect("plain data");
        let hello = self.hello.as_ref().expect("waited");
        self.mailbox.put(&Message::Welcome { sealed: sealed::seal(&hello.device, &context(&self.link.zone), &welcome)? }).await?;
        Ok(id)
    }
}

/// The joiner's side.
pub struct Join {
    link: Link,
    key: DeviceKey,
    mailbox: Mailbox,
    hello: Hello,
    reveal: Option<Reveal>,
    welcome: Vec<Vec<u8>>,
    until: Instant,
}

impl Join {
    pub async fn start(link: &Link, name: &str, patience: Duration) -> Result<Join> {
        let key = DeviceKey::generate();
        let hello = Hello { device: key.id(), name: name.into() };
        let mailbox = rendezvous(link);
        mailbox.put(&Message::Hello(hello.clone())).await?;
        Ok(Join { link: link.clone(), key, mailbox, hello, reveal: None, welcome: vec![], until: Instant::now() + patience })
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
                _ => {}
            }
        }
        Ok(())
    }

    /// The code to compare. `phrase` is the public key of this person's recovery phrase, for the
    /// case that they are new to the zone.
    pub async fn code(&mut self, phrase: &str) -> Result<String> {
        while self.reveal.is_none() {
            self.poll().await?;
            tokio::time::sleep(POLL).await;
        }
        let reveal = self.reveal.as_ref().expect("waited");
        let (card, vouched) = match &reveal.person {
            Some(p) => (Card::new(&self.link.zone, p, &self.key, &self.hello.name), vec![]),
            None => Card::first(&self.link.zone, phrase, &self.key, &self.hello.name)?,
        };
        self.mailbox.put(&Message::Card { card, vouched }).await?;
        Ok(code(&self.link.zone, &self.hello, reveal))
    }

    /// Waits for the inviter's yes.
    pub async fn finish(mut self) -> Result<Zone> {
        loop {
            self.poll().await?;
            for sealed in std::mem::take(&mut self.welcome) {
                if let Ok(plain) = sealed::open(&self.key, &context(&self.link.zone), &sealed)
                    && let Ok(w) = serde_json::from_slice::<Welcome>(&plain)
                {
                    return self.enter(w).await;
                }
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn enter(self, w: Welcome) -> Result<Zone> {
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
        Ok(zone)
    }
}
