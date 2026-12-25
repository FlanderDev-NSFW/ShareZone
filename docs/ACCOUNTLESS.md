# ShareZone without accounts

**Status (2026-12-25): all apps and the server work this way**; what [DESIGN.md](DESIGN.md) says about accounts is history. The code is `crates/sharezone-accountless`, the server is `crates/sharezone-server`. Parts marked *design only* have no code yet.

## 1. Goal

No sign-up, user names or passwords, and a server that doesn't know who its users are, who shares with whom, or which zones exist. Contents were already hidden from it; this is about everything around them.

| The server knows | with accounts | without |
|---|---|---|
| User names, password hashes, devices per person | yes | – |
| Zones, their members and roles, who did what | yes | – |
| Zone and device names | partly | – |
| File lists | encrypted or not at all (DESIGN.md §14) | not at all |
| IP addresses and times of connections | yes | yes |
| That some mailbox is in use, and roughly how much | – | yes |

## 2. The parts

- **Keys instead of accounts.** A device makes a new key pair for every zone it's in. A person is a *recovery key*, also a new one per zone, that vouches for their first device. So the same person in two zones can't be recognised by their keys, not even by members of both. Names are chosen per zone and seen by its members only.
- **The zone log** (§4): signed changes, kept by the devices. It says who is in the zone. No server decides on it or puts it in order.
- **The zone key** (§5): a new one after every change in who is there, sealed to each device.
- **Mailboxes** (§3): the server's only job for zones. They hold sealed items for a while, for devices that aren't online at the same time.
- **Links** (§6): how people and devices are added.

File transfers stay as they are: directly between devices, or through the relay if that isn't possible (§7).

## 3. Blind mailboxes

A mailbox's address is an Ed25519 public key. The private key and the encryption key are derived (HKDF) from one secret: the zone key, or the secret in a link. So whoever has the secret finds the mailbox, may read and write it, and the server needs no list of who may.

- The server has them under `/api/v2`, separate from everything that needs an account. `POST /box/{address}` puts an item in, `GET /box/{address}?since=n` reads what's new. Each request is signed over method, address, position, time and body. Clocks may differ by five minutes. Sending something again is harmless: the same item is kept once.
- Items are encrypted with XChaCha20-Poly1305 and padded to 1, 4, 16, 64 or 256 KiB. Other sizes are refused.
- **In memory only**, 30 days at most. Each start of the server has a random number; if it changed, devices put back what's missing. Nothing is lost as long as one device that has it comes online.
- A full mailbox refuses new items; it doesn't push out old ones.
- **Access code:** a server can ask for one (`SZ_ACCESS_CODE`). It's part of the address, `https://example.org/<code>`, so zones and links carry it along. It keeps strangers from using the server and its relay, nothing more: everyone in a zone can see it.
- **Limits per network address** (`limits.rs`), for servers that are open to everyone: how much it may leave there (64 MiB at once and a tenth of that more per day, so that one address never takes up more than half of the memory), requests (20 per second, 1000 at once) and live connections (200). In IPv6, a /56 counts as one address. The server counts in memory only what came from an address, not which items or mailboxes. With an access code, the first limit is off.
- **News at once:** on the WebSocket `/live`, a device names the mailboxes it wants to watch, each request signed like the others. The server then says "news" and in which of them, and the device reads those. An idle zone causes no requests. There's one connection per zone, so that the server isn't told that two zones belong to the same device (§8 says what it can guess). If the connection breaks, devices come back after a pause that grows and is partly random.

The current key's mailbox holds the whole log. The mailboxes of earlier keys only get a pointer to a later key: the key op, sealed to the devices that are still in. A device that was away follows from one to the next; a pointer has to fit everyone who had the earlier key and is still in, or another one is added. Someone who was removed sees that there was a change and how many devices there are, but no names and nothing further.

**One mailbox for each two devices.** Whoever has the zone key can fill its mailbox with rubbish, and nobody sees who it was. So any two devices of a zone also have a mailbox that only they can find: its secret is made from their two device keys (X25519). It's nearly always empty, and used for this:

- *The zone's mailbox is full.* Changes in who is in the zone go through the pair mailboxes then, so that whoever fills it can still be removed. If the key is at least an hour old and what still holds would fit well into a new mailbox (4 MiB), a device makes a new key, and with it an empty one. That also helps when it was filled up honestly.
- *A key was sealed wrongly*, by mistake or on purpose: the device it doesn't fit says so, and another one gives it the key.

Someone who fills up a pair mailbox only harms the messages between themselves and one other device.

## 4. The zone log

Every change is an op, signed by a device, that names the latest ops its author knew. That makes a graph: two people can change a zone at the same time, with no one deciding who came first. Who is in the zone follows from the *set* of ops, so devices that have the same ops agree, in whatever order they got them.

| Op | By | |
|---|---|---|
| `genesis` | the creator | starts the zone; its hash is what everything goes back to |
| `admit` | an owner | a new person with their first device, as member or viewer |
| `promote` | an owner | makes someone an owner |
| `set_role` | an owner | member or viewer; two at the same time: the lower one |
| `revoke` | an owner, or oneself | removes from the zone; also leaving and stepping down |
| `add_device`, `remove_device` | the person's devices or recovery key | |
| `undo` | the recovery key | takes back removals of devices |
| `words` | the person's devices | makes or agrees to further recovery words (§6) |
| `refuse` | the person's devices | says that such words weren't theirs |
| `key` | any device in the zone | the new zone key |
| `version` | an owner | from now on, later rules count here (below) |
| `settings` | an owner | the zone's name, how long files stay listed, whether location data is taken out of photos |

**The rules**

1. *An op must have been allowed as far as its author knew.* Judged by the ops before it only, so this never changes afterwards.
2. *Ownership is a tree.* The creator is at the top; whoever makes someone an owner is above them. An owner can be removed only by one above them, or step down. Any owner can remove people who aren't owners.
3. *What a removed owner did without the remover having seen it doesn't count.* Clocks can't be trusted, so there is no telling an op that was really made earlier from one made up later to look like it. Both are dropped; what was honest has to be done again.
4. *A person's devices can remove each other, and that always counts*, even if both do it at once. With a stolen phone both end up out: annoying, but the thief isn't in. The recovery key brings the person back.
5. *A removal freezes the past.* What a removed owner did, and the remover knew of, stays as the remover saw it. Without this rule, a removed owner could make up something "earlier" that undoes it.
6. *Stepping down ends an ownership everywhere*, including for what the same person's other device does with it at that moment.

7. *New recovery words count unless another device of that person refuses them* that doesn't rely on them itself, by having made or agreed to them, or because everyone who let it in had. What a device can't have known when it was added doesn't tie it.

**Later versions.** An op that a program doesn't know is kept and passed on, but changes nothing. That's only right for things that needn't be understood. So a zone has a version, 1 today, which an owner raises when changes need new rules; it never goes down. A program that doesn't know that version shows the zone as it was, says that ShareZone has to be updated, and does nothing in it any more: it would come to other results than the others. Links name the version as well. Kinds of messages, notes and files that a program doesn't know are left out or shown as "other".

**Why a tree?** The hard question is what happens when two owners remove each other at the same time. Letting both removals count, as [p2panda](https://docs.rs/crate/p2panda-auth/0.4.0) does, lets one rogue owner take everyone down with them. Letting the more senior one win needs an order that a removed owner can't fake; the [discussion in local-first/auth](https://github.com/local-first-web/auth/discussions/35) shows how a forgotten device of a removed admin comes back to do just that. In a tree the case doesn't exist: of two owners at most one can remove the other.

**What that means for users**
- Nobody can remove the creator. If the creator goes rogue, the others have to make a new zone.
- Two owners made by the creator can't remove each other. The app has to say so ("Only Anna can remove Bob").
- If the only owner leaves, the zone goes on, but nobody can invite or remove any more. The app has to ask for a successor first.

- Any owner can raise the version, also one who only wants to do harm. Older programs then stop in this zone until they are updated, which doesn't help if there is no such version. An owner can do worse, though.

## 5. The zone key

- A key's id is its hash, so a device sees whether it was sealed the right key.
- A key op counts as current if it's sealed to exactly the devices that are in, and its author knew of every removal. Any device of the zone that finds no such key makes one. If several do so at once, the lowest op hash wins, and all of them keep working for reading.
- A removed person's device is thus shut out as soon as one other device has heard of the removal. Until then it can read what's new. That is not different from today, where an owner's device has to be online.
- New members get the current key only. What was listed before, the devices that share it list again under the new key.

## 6. Joining by link or QR code

The link holds the server's address, the zone's id, a secret, and a commitment to a random number. About 120 characters, a small QR code.

1. The joiner's device puts its new key and a name into the mailbox that the link's secret leads to. The inviter's device accepts only one; a second one stops the joining on both sides.
2. The inviter's device reveals the random number. The joiner's checks it against the commitment.
3. Both show a six-digit code made from all of it. Whoever put their own key in between had to choose it before they could know the code, so they have one try in a million.
4. The inviter confirms. Their device adds the person or device to the log, makes a new zone key and sends it, sealed to the joiner's device. The link's secret alone doesn't open it.

The link names the zone's first op through the commitment, so the joiner ends up in this very zone and can check its log from the start. When the QR code is scanned from screen to screen, comparing the code adds little, and the app may leave it out. For a link sent through a messenger it matters.

Only owners invite people. Any device can link another one of the same person, and one link brings all zones that the first device is in at that moment. A zone joined later on one device has to be linked to the others again.

The names that a person and a device have in a zone are set when joining. Changing them later only counts for zones joined after that.

### Recovery

Each person has a *recovery phrase*, made on the first start and shown once. Devices keep only its public key. For each zone they make a recovery key, use it to vouch for the first device, seal it to the phrase, put that into the log and forget it. So a stolen device can't take over, and any member's copy of the log can give the recovery key back.

After losing all devices: enter the phrase on a new one, and let any member send a link. The phrase opens the recovery key, which signs in the new device and removes the old ones; membership and role stay. This takes one link per zone. Without a phrase, one is simply invited again as a new person. The creator of a zone should have it, since nobody else can restore their place. Coming back removes every device that person ever had in the zone, and with them what those had added.

**Lost words.** As long as there is a device, it can make new words. They get a recovery key of their own in each zone. The person's other devices are told and ask: "Was that you?"

- *Yes* makes the new words theirs, too.
- *No* takes the words out, together with the device that made them. So someone with a stolen device can't use it to come back after the owner has removed it: the owner says no, or uses the old words, which count for more than what the stolen device did.
- Nobody answers, or there is no other device: the new words work.
- **The old words go on working.** Otherwise a thief could put them out of use. Someone whose words were *stolen* therefore has to leave and be invited again as a new person.
- A zone whose words aren't the ones typed last shows that they won't bring one back there.

## 7. Files

**What devices tell each other.** Besides the log, the current key's mailbox holds two kinds of signed notes. Of several about the same thing, the author's latest counts. They never go into earlier keys' mailboxes, where someone who was removed could still read them.

- *Listing:* a file's name, size, type and BLAKE3 hash, until when it's shared, or that it no longer is. So the lists reach devices that are never online at the same time, which DESIGN.md §14 can't do. Any device may pass them on, for example after the server restarted. Only listings by members and owners count. A device may have 5000 at once.
- *Presence:* the device's transport key and addresses, and where it can be woken.

**Transport keys** are random, new at every start and for every zone. The relay sees them, and with one key for all zones, someone who is in two of them could tell that it's the same person. The price is one endpoint, and one connection to the relay, per zone.

**Getting a file.** The receiver calls the source directly; no server takes part. It knows the source's transport key from its signed presence. For itself, it signs both transport keys and the zone with its device key, so that the proof is of no use for any other connection. Then the source checks, in this order:

1. The proof. If it's wrong, the answer is the same as for a device that isn't in the zone.
2. Its own zone log, after looking for news on the server (at most every two seconds, for up to five seconds). If the server can't be reached, what is known has to do: devices that know each other don't need the server for a transfer.
3. That it shares this file right now.
4. Its user, depending on the request policy as today: own devices get files without asking, by default. After the answer, steps 2 and 3 are repeated.
5. That the file hasn't changed since it was listed. What is in there now was never shared.

Interrupted downloads continue where they stopped, and the whole file is checked against the hash. That part is the code the apps use today (`core/src/net.rs`). If the source has started again and moved, the receiver looks for its new presence and tries once more.

**Previews** are too large for the mailbox (8 MiB per zone key), so they come from other devices. The listing holds the preview's hash. A device that wants one asks the source, or else anyone else who is online and has it; the hash makes sure nobody hands on another picture. So previews also arrive while the source is asleep, once someone has them. As today, they are given to every member without asking, but only for files that are shared right now. Nobody is woken for them. Devices delete them with the listing, and keep at most 64 MiB of others' previews per zone.

**Relay only.** A device can send everything through the relay and leave its addresses out of its presence. Then other members don't learn its IP address.

**Waking a sleeping device** (`wake.rs`). A phone puts its UnifiedPush address into its presence, a different one for each zone, and it stays there when the phone says goodbye. If a device can't be reached within three seconds, the caller sends a knock straight to that address: signed by the caller's device, encrypted for the phone (Web Push, RFC 8291), and good for ten minutes. The phone checks that the knock comes from someone who is in the zone, goes online, and the caller finds it by its new presence. If that doesn't happen within 25 seconds, the source counts as offline.
- The push service sees the sender's IP address and that this phone is woken, but not by whom or for what. ShareZone's server has no part in it.
- The address is a member's choice, so knocks go out over HTTPS only and never follow a redirect. Otherwise a member could make others send something into their own home network.
- A device that is set to relay only doesn't knock, since that would show its IP address to a service that another member chose. It can get files only from devices that are awake.
- Someone who has left still knows the address. They can't read anything with it, and their knocks are ignored, but each one costs a little battery. A device notices this, even if it slept through that person's whole stay, and the app then asks UnifiedPush for a new address.
- **On Android** each zone has a registration of its own with the push app (`Push.kt`). The app is connected while it's on screen, sends or receives something, has a question or an invitation open, or was knocked for; otherwise it says goodbye and keeps only the push addresses. After a knock it stays for 40 seconds. If Android doesn't let it start its service from the background, it tries without, and shows a notification to tap.

**On disk** (`disk.rs`). One SQLite file holds all zones of a device. Device keys and zone keys in it are encrypted with a storage key, which the platform protects as it does the device key today (keyring, Android Keystore). Names and lists aren't: whoever can read the file can usually read the shared files, too. How far a mailbox was read is written in one step with what was read, since the server won't be asked for it again. A crash therefore costs nothing but what hadn't been told to anyone yet. Only one program at a time can open the file.

**A copied file.** Two devices with the same keys would take each other's news for their own, and only one could be reached. Each presence names the transport key of the running program, so a device notices when someone else speaks for it. A restored backup is the usual case: the other one never answers, and everything goes on as before. If it does answer, two programs are running. Then one of them goes on as a device of its own, with "(copy)" after its name: it makes new keys, adds itself with the old ones and tells the user. Files that the copy knew as its own stay with the original.

**The relay** is for whoever may use the server. It can't know who that is, so the web server in front of both asks the server first, with the access code that devices send along. Each device may send 8 MiB per second through it (`deploy/relay.toml`).

### Several zones on one device

`hub.rs` is what an app talks to. It keeps all zones of a device open, each with its own keys and connections, and does what concerns them together: sharing a new file in the zones that want it, downloads and questions, invitations that are under way, linking a further device, and leaving. Someone who leaves while the server is away is out on their own device at once; the zone is forgotten there only after the others were told.

## 8. What this doesn't hide

- **From the server:** IP addresses, when a device connects, and which mailboxes it asks for over the same connection. From that, a curious operator can guess that these mailboxes belong together, and that the devices asking for the same mailbox share a zone. Separate connections and random delays blur it; Tor or a VPN hide the address.
- **From other members:** the IP address, unless the device is set to "relay only", which costs speed. Members also see each other's names, number of devices and all changes since the zone began.
- **From the relay:** that two addresses exchange data, and how much. Not which devices or people those are, beyond their IP addresses.
- **From the push service of a sleeping device:** the IP address of whoever wakes it, and when.
- **From someone who was removed, until the others know:** if the server is down, a device that hasn't heard of a removal still answers. The removal takes effect there once it can reach the server.

## 9. Open points

- **A member can fill up the zone's mailbox** again and again. It stays possible to remove them, but nobody can tell who it was: rubbish carries no signature.
- **Open servers** can be filled up by someone with many network addresses. An access code helps.
- **The log only grows.** 300 changes are about 140 KB and take well under a second to check. Summaries for old zones can come later. A key op names every device, and with the size limit for ops there's room for roughly 200.
- **Rule 3 costs honest work** if an owner is removed while they were adding people offline. The app should show what was dropped.
- **Names are free to choose.** Two people can use the same. The app should show the short key next to equal names.
- **Stolen recovery words** can't be put out of use (§6).
- **The protocol** is our own combination of known parts and hasn't been reviewed by anyone else.

## 10. What the tests show

`cargo test -p sharezone-accountless`.

- **Agreement:** random zones, with everyone acting on what they happen to know, come out the same for any order of the ops.
- **Removed owners:** random attacks by removed owners, on their own old state and on the full one, change nothing for the others. These runs found holes that the design on paper had: rules 5 and 6 come from them. So did three in the prototype: made-up changes that kept putting the current key out of use, viewers who couldn't add a second device, and someone who was removed and promoted at the same time, and then waited for a key in the wrong mailbox.
- **Recovery words:** the same with thieves who have one device of someone and make, agree to and refuse words with it. Whoever still has the old words, or an untouched device, gets their place back, and nothing the thief made holds after that. These runs found two holes, both in what a thief can claim not to have known.
- **Rubbish in mailboxes, wrongly sealed keys, copies, backups and later versions** each have a test of their own (`src/tests.rs`).
- **Over a real server** (HTTP, on one machine): random zones with joining, removals, absences and restarts of the server. Everyone who is in agrees after at most two rounds, and nobody who is out has the current key.
- **What the server has** was searched for names, ids, keys, file names and addresses: nothing.
- **Restarts:** in the random zones, programs also crash at any moment and go on from what they had last written. Files stay shared after a crash.
- **Files:** real transfers over iroh on one machine, directly and through a real relay with direct connections turned off. Also an interrupted download that continues, damaged parts, a restart of the source, a server that is away, and a changed or withdrawn file. Strangers, a removed member, and a stolen or replayed proof are all refused.
- **News:** one shared file costs three devices nine requests together, and an idle zone none. After a restart of the server, four devices put everything back with nine items.
- **Waking:** a phone that was stopped or killed is woken over a stand-in for a push service and hands over the file, within about four seconds. Strangers, removed members, old knocks and knocks for others don't wake it.
- **Previews** arrive from another member while the source is away; a swapped picture is refused.
- **Invitations at leisure:** both sides hear of each other within seconds, even if the link is opened or confirmed much later.
- **The desktop app** (`desktop/tests/transfer.rs`, and by hand with two copies on Linux): first start, inviting, roles, sharing, questions, stopping to share, removing, a second device with one link, recovery with the phrase, the server being away, leaving everything and starting over.
- **The command-line version** (`crates/sharezone-cli/tests/processes.rs`, real processes on a real server; the terminal UI by hand in a terminal, and its screens in tests): setting up, inviting and comparing numbers with and without the service, another device with one link, recovery, roles, watched folders, questions, a server that is away, the change from the version with accounts, and a service of another version.
- **The Android app**, without a phone: `crates/sharezone-ffi/tests/phones.rs` has two phones share a photo through the interface that Kotlin uses. `CoreTest.kt` runs the app itself on the JVM, with the real core and a real server: an update from the version with accounts, first start, inviting, comparing the number, files in both directions, a question answered from the notification, going to sleep and back, leaving everything, and beginning anew as someone's second device.

- **Different networks:** release 0.7.0 on a PC and a Raspberry Pi in two networks, over a public server with an access code behind a Cloudflare tunnel: joining by link, a 20 MB file, and a 5 MB file with both sides set to go through the relay only.

- **The setup in `deploy/`** with its web server and the real relay: only with the access code, limits also for those who pretend to be someone else, news at once, and a file through the relay (`tools/test-setup.sh`).

Not tested: a real push service, a real phone, large zones, and long absences beyond the 30 days.

## 11. The way there

1. ~~Zone log, mailboxes and joining as a prototype~~
2. ~~Presence, lists through mailboxes, and transfers admitted by the zone log~~
3. ~~Keeping zones on disk; live updates; waking phones by push; previews~~
4. ~~The apps: first start with a name only, zones by link or QR code, recovery phrase~~ (the old zones stay in `state.db`, which the new versions neither read nor delete)
5. ~~Take out accounts, sessions, admin pages and the server's database~~

**Related work:** [Keyhive](https://inkandswitch.com/keyhive/notebook/02) (group keys without a server), [local-first/auth](https://github.com/local-first-web/auth), [p2panda](https://docs.rs/crate/p2panda-auth/0.4.0), and [SimpleX](https://github.com/simplex-chat/simplex-chat/blob/stable/docs/SIMPLEX.md) (messaging without user ids).
