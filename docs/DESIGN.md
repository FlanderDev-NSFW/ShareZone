# ShareZone — Design

Status: **draft for review** · 2026-12-12 · M0 spikes passed ([SPIKES.md](SPIKES.md)) · M1 server core deployed (§6.1, §9) · M2 core crates done (§5, §10) · M3 Android detection and listing done (§7, §10) · M6a desktop detection and listing done (§12) · M4 transfers, M5 polish and M6b desktop transfers done (§10) · M7 Windows desktop built, only tested under Wine so far (§12.6)
Background research: [reports/Android reactive file detection.md](../reports/Android%20reactive%20file%20detection.md)

ShareZone moves files between your devices without you having to organise anything. Each device quietly notices the files you've just created. Every device in the same **zone** sees a list of them, and any of those devices can request a file. The file then goes straight from one device to the other, through a relay on the Pi only when a direct connection fails, and it is always end-to-end encrypted.

---

## 1. Goals and non-goals

**Goals**
- No-effort sharing of *recent* files (photos, videos, screenshots, screen recordings, downloads) among devices.
- Event-driven and battery-friendly on Android: no polling loops and no always-on socket by default.
- Peer-to-peer first. The self-hosted server coordinates and acts as relay of last resort.
- End-to-end encryption: the server (and Cloudflare) can't read file contents, names or thumbnails.
- Multi-user: users, global roles, zones with per-zone roles.
- One Rust core shared by Android, desktop and server.

**Non-goals (for now)**
- A browser client. iroh is native-only (see §3.2).
- Full folder sync or backup. Only recent files appear, and entries expire.
- Server-side storage of files. The relay streams bytes live and stores nothing. The encrypted file *lists* are stored on the server or, if its operator chooses so, only on the devices (§14).
- Play Store distribution. The APK is sideloaded.

---

## 2. Decisions

| Area | Decision |
|---|---|
| Name / repo | **ShareZone**, public GitHub repo [`FlanderDev-NSFW/ShareZone`](https://github.com/FlanderDev-NSFW/ShareZone) under AGPL-3.0 (private until 0.4.1), Cargo workspace; developed on Linux (§9) |
| Stack | Rust core + Rust server; Android = Kotlin/Compose shell via **UniFFI**; desktop = **GPUI**, Linux first (§12; detection and listing done in M6a, transfers after M4) |
| Transport | **iroh**: LAN direct, hole-punched QUIC, then a self-hosted iroh relay. Connections are authenticated to device keys |
| UDP rendezvous / STUN | Deferred; self-host later. Until then, cross-network transfers mostly use the relay |
| Relay path | iroh relay **through the Cloudflare tunnel**, to be revisited if Cloudflare terms or limits bite |
| Offline source | **Fail fast**: no answer within ~15 s of a push wake means offline |
| Wake-up | **UnifiedPush via ntfy self-hosted on the Pi** (default); presence mode is **user-selectable** (push-wake or persistent service) |
| Encryption | E2E: per-device keys, zone keys sealed to each device, encrypted metadata and thumbnails |
| Device trust | A new device is **approved from an existing trusted device** (QR / code) |
| Accounts | **Invite links + password** (Argon2id); no open registration |
| Roles | Global: Admin, User. Per zone: Owner, Member, Viewer |
| Administration | **In the apps**; the server is API-only (plus a first-run bootstrap invite) |
| Request policy (default) | **Auto-send to devices in zones of your own; ask when other users request.** Per-device override |
| Detection scope | Photos and videos (MediaStore) and Downloads; **opt-in All files access** for non-media downloads |
| Change semantics | **New files** and **propagated deletes**; edits and renames are ignored |
| Listing | Encrypted thumbnails, auto-expire (**default 7 days, zone-configurable**), opt-in auto-pull per zone, manual share-sheet target |
| Data-use policies | Metadata syncs on any network; transfers have a Wi-Fi-only option; pause on low battery |
| Battery exemption | **Strongly recommended, optional**; without it, requests degrade to a "tap to share" notification |
| EXIF GPS | **Original bytes by default**; strip location as an option (per zone or per device) |
| Distribution | Sideloaded APK, **minSdk 29** (Android 10) |
| MVP scope | Everything except the desktop app (whose transfer-free half, M6a, was built early because it doesn't depend on M4) |

One earlier decision was dropped: the "24 h relay store". With iroh the relay only forwards encrypted QUIC packets live. Interrupted transfers resume with a byte offset (§6.4), so no file content is ever stored on the server.

---

## 3. Architecture

```
┌─────────────── Android phone ───────────────┐        ┌──────────── Raspberry Pi (Docker) ────────────┐
│ Kotlin shell (Compose UI, WorkManager,       │        │  sharezone-server (axum)                       │
│  MediaStore, FGS, UnifiedPush)               │ HTTPS  │   ├ REST API + WebSocket events                │
│        │ UniFFI                               │◄──────►│   ├ SQLite (rusqlite, WAL)                     │
│ sharezone-core (Rust)                        │  via   │   ├ ntfy publisher (Web Push, RFC 8291)        │
│   api client · crypto · roster · transfer    │ CF     │   └ iroh relay (/relay, WebSocket)             │
│   iroh endpoint                               │ tunnel │  ntfy (UnifiedPush distributor backend)        │
└───────────────┬──────────────────────────────┘        └───────────────────────▲───────────────────────┘
                │  iroh QUIC: LAN direct  /  hole-punched  /  via relay          │
┌───────────────▼──── Linux desktop (M6) ───────┐                                │
│ GPUI app · sharezone-core · inotify watcher    │────────────── HTTPS ───────────┘
└────────────────────────────────────────────────┘
```

**The server is trusted for availability, not for confidentiality or integrity.** It routes requests, stores encrypted blobs (with `SZ_LISTS=devices` only sealed zone keys, §14) and wakes devices. It can deny service, but it can't read files or metadata, and it can't add a device to a zone without the zone's own devices noticing (§5).

### 3.1 Repository layout

```
ShareZone/
├ Cargo.toml                 # workspace
├ crates/
│ ├ sharezone-proto/         # API types, serde, versioning (shared by all)
│ ├ sharezone-crypto/        # device keys, certificates, roster log, signed key envelopes, blob AEAD
│ ├ sharezone-core/          # client logic: API client, local store and index, verified sync (M2); transfer engine (M4)
│ ├ sharezone-ffi/           # UniFFI bindings over sharezone-core
│ └ sharezone-server/        # axum server + iroh relay + ntfy publisher
├ android/                   # Gradle project (Kotlin, Compose), consumes sharezone-ffi via cargo-ndk + uniffi-bindgen
├ tools/                     # build-android.sh (native libs, bindings, APK), build/install-desktop.sh, server build helpers
├ desktop/                   # GPUI app, crate sharezone-desktop (M6, §12)
├ deploy/                    # docker compose for the Pi (server + ntfy)
├ docs/                      # this doc, protocol spec, threat model
├ reports/ research_notes/   # research
```

### 3.2 Why iroh

iroh 1.x gives us, in a single library, LAN direct connections, QUIC hole-punching, relay fallback, and connections authenticated by the device's Ed25519 key. That's the whole transport ladder plus E2E in transit. The cost is native-only clients and a fast release cadence; pin the version and track security releases. **Verified in M0:** the iroh relay works behind the Cloudflare tunnel. Peers hole-punch direct within <0.4 s, even phone-on-mobile ↔ home over IPv6. Relay-only runs at about 1 MiB/s, limited by the home upload link. On Android the core must call `ndk_context::initialize_android_context` once through a small JNI function, which iroh's network monitoring needs.

### 3.3 Server components
- **axum + tokio** for REST and the WebSocket event stream (heartbeat every 30 s; clients reconnect with a cursor).
- **SQLite** via rusqlite in WAL mode; one file at `/data/sharezone.db` on the RAID.
- **iroh relay** as a sidecar container; Caddy routes `/api/*` to the server and everything else (`/relay`, `/ping`, `/generate_204`) to the relay, so both share one hostname.
- **Push publisher**: encrypts Web Push (RFC 8291, aes128gcm) payloads, maximum 4 KB, to each device's UnifiedPush endpoint on the self-hosted ntfy. No VAPID: ntfy's UnifiedPush topics don't require it.
- **Janitor task**: expires entries and thumbnails, prunes stale requests and dead push endpoints.

---

## 4. Identity, accounts and roles

- **User account:** username plus password (Argon2id). Created only from an **invite link**, which carries a one-time token and is optionally pre-assigned to a zone and role. Global role: `admin` (manage users and invites, see all zones' *structure*) or `user`.
- **Bootstrap:** while the server has no users it creates a one-time **setup invite** (admin role, valid 7 days) at every start, logs it and writes it to `/data/setup-invite.txt`. Each restart replaces the previous unredeemed one. After that, everything is administered in the apps.
- **Invites into a zone** create the account immediately but only make the user a *pending* member; an owner device then signs `add_member`, because the server can't write the roster.
- **Device:** each install generates an **Ed25519 device key**. Its public key is the device ID and the iroh `NodeId` (the same key, so the transport authenticates the device directly). An X25519 key for sealing is derived from it.
- **Session:** password login, then the server issues a challenge, the device signs it, and the server returns a session token bound to that device key. A password alone never yields a usable device.
- **Zone roles:**
  - `owner`: manage members, roles, settings (expiry, GPS stripping default) and the roster.
  - `member`: publish entries and request files.
  - `viewer`: request only. The server rejects entries a viewer publishes, and viewers can't distribute zone keys.
- **Login throttling:** 10 failed logins per username per 15 minutes, then HTTP 429. Unknown usernames are checked against a dummy hash, so timing doesn't reveal which usernames exist.

---

## 5. Cryptography and trust

### 5.1 Device linking (new device for an existing user)
1. The new device logs in with the password and registers its public key. Its state is `pending`.
2. It shows a QR code (public key plus a 6-digit confirmation code derived from the key) and a **fingerprint**: 16 hex digits, the first 8 bytes of SHA-256(`"sharezone/v1/link-fingerprint\0"` ‖ device id), shown as `abcd-ef01-2345-6789`.
3. An already-trusted device of the same user confirms it: the phone scans the QR code (full device id); a device without a camera, like the desktop, shows the pending device's code **and** fingerprint to compare with the new screen (64 bits, so a server can't grind a matching key, §11). Either way it signs a **device certificate** `{user_id, device_pubkey, name, created_at}`.
4. The server stores the certificate. Every device verifies certificate chains back to the user's **first device**, which is trusted on first use and pinned by the other devices and by zone owners.

If **no** active device is left (signed out of the only one, or all lost), there is nobody to approve: see §5.6.

### 5.2 Zone roster (who is in a zone)
- The **roster** is an append-only log of signed operations (`add_member(user, role)`, `add_device`, `remove_*`, `set_role`). Each operation is signed by a device of a zone **owner** and chained by hash.
- The server stores and serves the log, but can't forge entries. Every client verifies it before trusting a peer. A device is in the zone only if the roster lists it **and** it has a valid device certificate.
- When an owner adds a user, all of that user's certified devices join automatically, and new certified devices of that user join without an extra owner step (a policy flag on the zone, default on). With the flag off, the server excludes a newly approved device until an owner signs `add_device`.
- The server enforces chain position (`seq`, `prev_hash` = hex SHA-256 of the previous op's signing bytes), the signature, that the signer is an active device of a current owner, and invariants (can't remove or demote the last owner). Signing bytes: `"sharezone/v1/roster\0" ‖ zone_id ‖ seq (u64 BE) ‖ prev_hash ‖ 0x00 ‖ JSON(op)` (see `sharezone-proto`).

### 5.3 Zone keys
- Each zone has a symmetric **zone key** (32 bytes) with an **epoch** number.
- The key is delivered to each device in the roster as a **signed sealed box**, stored on the server as `(zone, epoch, device) → envelope`. A plain sealed box hides its sender, so a malicious server could seal a key *of its own* to a device and read everything encrypted with it; the signature closes that.
  - Format v1, 201 bytes: `0x01 ‖ sender_pub[32] ‖ eph_pub[32] ‖ nonce[24] ‖ ct[48] ‖ sig[64]`.
  - Sealing: X25519 between an ephemeral key and the recipient's device key (Ed25519 converted to X25519), HKDF-SHA256 (`info = "sharezone/v1/zone-key-seal\0" ‖ eph_pub ‖ recipient_x`), XChaCha20-Poly1305 with AAD `"sharezone/v1/zone-key\0" ‖ zone_id ‖ epoch (u32 BE) ‖ recipient_pub ‖ sender_pub`.
  - Signature: the sender's Ed25519 over `"sharezone/v1/zone-key-envelope\0" ‖ zone_id ‖ epoch ‖ recipient_pub ‖ envelope[..137]`.
  - A device accepts an envelope only if the sender is a certified device of a Member or Owner that the verified roster admits (the same rule the server applies to `PUT /keys`). Once accepted, a key is stored locally and never re-checked.
- A new device receives the current key from any online zone device with the right to share it (an owner, or the user's own linked device), sealed to the new device.
- **Rotation:** whenever a member or device is removed, an owner device creates epoch n+1 and seals it to the remaining devices. Old epochs stay readable for existing entries; removed devices never get new ones.
- MLS is deliberately not used; pairwise sealing is simpler and fine for small zones.

### 5.4 What's encrypted where

| Data | Protection | Server sees |
|---|---|---|
| Entry metadata (name, size, MIME, BLAKE3 hash, date taken, kind) | XChaCha20-Poly1305 with the zone key, `nonce[24] ‖ ct`; AAD = `"sharezone/v1/entry-meta\0" ‖ zone_id ‖ epoch ‖ entry_id ‖ source_device` | entry ID, zone, source device, ciphertext size, timestamps |
| Thumbnail (~8–20 KB: WebP from Android, JPEG from the desktop; clients detect the format by its magic bytes; the server caps the ciphertext at 64 KB and the core drops larger ones) | same scheme, own nonce, AAD label `"sharezone/v1/entry-thumb\0"` (so a thumbnail can't pass as metadata) | blob size |
| File bytes in transit | iroh QUIC (TLS 1.3 to the peer's NodeId); the relay only forwards ciphertext | nothing |
| Push payload | Web Push encryption to the device's UnifiedPush keys; contains only a kind and a request or zone id | nothing (ntfy sees opaque bytes) |

The BLAKE3 hash in the metadata lets the receiver check that it got exactly the advertised file.

### 5.5 What clients verify (M2, `sharezone-core`)
- **Certificates:** each user's chain is verified back to their self-signed first device, which is pinned on first sight (TOFU). A different anchor later is an error. The exception is a user who lost all their devices, which needs a confirmation (§5.6). Every verified device is remembered, so a signer that is revoked afterwards still vouches for certificates it issued.
- **Roster:** the whole log is replayed with the server's own rules (chain position, `prev_hash`, signature, signer is a certified owner device, last-owner invariants). Op hashes are stored, and a later log must extend the stored prefix, so a server that rewrites history is caught. To verify ops signed by devices that were revoked since, and devices certified by one, clients fetch `GET /zones/{id}/signers` (all devices, any state, of every member and every user who signed an op).
- **Entries:** shown only if the source device is certified and admitted by the verified roster and the blob decrypts under the zone key; anything else is cached with a `problem` and not shown as content. When a new key arrives, entries are re-fetched so earlier undecryptable ones resolve.
- Server member lists that disagree with the roster are surfaced as warnings (§8).

### 5.6 Starting over: an account without any device left
Signing out revokes the device. When it was the only one, the next sign-in has nobody to approve it. The server makes a device active when the account has no other active device, so the new device starts a **new chain**: it signs its own certificate, like the very first device did. (Until 2026-12-15 every client refused a second self-signed certificate, so the account was locked out for good.)

The server could also invent such a device, so nobody who already knows the user accepts it silently:

- **A client that pinned the old chain** keeps the pin. The new chain counts as *unconfirmed*: its devices get no zone keys, their keys and entries are ignored. The app shows that Anna started over, with her new **account fingerprint**: the fingerprint of the chain's first device, which all her devices show under Devices. (Not the fingerprint of whichever device she uses: a false first device could certify her real one.) Only if hers is the same does the user confirm, and the pin moves. Everything else in the zone keeps working, unless the new device has changed the roster or the key in the meantime; that waits for the confirmation too.
- **It's only offered when the old chain is gone**, i.e. the server reports no active device of it. Two living chains are never legitimate and stay an error.
- **After confirming**, the old chain's devices are **history**: their signatures under roster operations still count (otherwise a zone its owner created could never be verified again), but they can't get or hand out keys or publish, even if the server calls them active again.
- **If a chain came and went unseen** (started over twice), confirming the newest one takes the skipped ones as history too. The app says how many, because a server could slip in a false one there.
- **A client that sees the user for the first time** pins the one living chain and takes the dead ones as history. That is the same trust on first use as always: such a server could just as well have shown a single false chain.
- **The new device itself** is in that position for its own account, so it needs no confirmation.

**Zones after that.** If no other device in the zone holds the current key, nobody can hand it over: an owner device then starts a new key epoch (older entries came from devices that are gone anyway). Otherwise it waits for a member to confirm it and hand over the key; an owner then changes the key once, because the old device still knows the previous one.

**A lost or broken only device** can't revoke itself, so the server still counts it as active and the new one waits for an approval that can't come. The password alone must not be enough to throw out all devices, so this takes the person who runs the server: `sharezone-server reset-devices <username>` revokes all active devices of the account (on the Pi: `sudo docker compose exec server sharezone-server reset-devices <username>`). After that, signing in works as above. The same happened when signing out without a connection, so both apps now keep the sign-in if the server can't be reached, and only drop it when the user insists.

**Tested (2026-12-15):** crypto unit tests for the rules above; `sharezone-core/tests/start_over.rs` against a real server (only device out and in again, twice; owner and member starting over with others in the zone; skipped chains; a member whose first device is gone; the operator's reset; sign-out without a connection; a server that inserts a device of its own into the database); and the desktop app by hand against a local server. The Android screens were tried on a phone against a local server, in both directions. Released as 0.4.1 on 2026-12-15, which runs on the server, the phone and the Linux desktop since that day. All clients in a zone need this version: older ones still refuse a second chain.

Not done: a recovery code to write down. It would spare the others the confirmation, but not the case where it's lost too.

---

## 6. Protocol

### 6.1 REST API (JSON over HTTPS, `/api/v1`)

Implemented in M1. The wire types live in `crates/sharezone-proto`; binary fields are base64url without padding, times are Unix milliseconds, and device IDs are the lowercase hex of the Ed25519 public key. Errors are `{code, error}` with a matching HTTP status. Everything except health, redeem, login and session needs `Authorization: Bearer <token>`. Most calls need an **active** device; a pending device can only use `/me`, `/devices`, push registration and the event stream (for its own approval).

| Group | Endpoints |
|---|---|
| Health | `GET /health` |
| Invites | `POST /invites` (admins: any; zone owners: user invites into their zone) · `POST /invites/{token}/redeem {username, password}` |
| Auth | `POST /auth/login {username, password, device_id, device_name, platform}` → `{challenge_id, nonce, device_state}` · `POST /auth/session {challenge_id, signature}` (signature over `"sharezone/v1/session\0" ‖ nonce ‖ pubkey`) → `{token, …}` · `DELETE /auth/session` · `GET /me` |
| Devices | `GET /devices` · `POST /devices/{id}/approve` (signed certificate; the first device posts a self-signed one) · `POST /devices/{id}/revoke` · `PUT/DELETE /devices/me/push` · `PUT /devices/me/addr` · `GET /devices/{id}/addr` (devices sharing a zone) |
| Admin | `GET /admin/users` · `PATCH /admin/users/{id} {role?, disabled?}` |
| Zones | `POST /zones {id, name, genesis}` · `GET /zones` · `GET/DELETE /zones/{id}` · `PATCH /zones/{id}/settings` · `GET /zones/{id}/roster?since=seq` · `POST /zones/{id}/roster` (signed op) · `GET /zones/{id}/devices` (active devices, with `has_current_key` and `online`) · `PUT /zones/{id}/waiting {devices}` (§14) · `GET /zones/{id}/signers` (M2: every device of users who signed the roster, for certificate chains) · `PUT /zones/{id}/keys {epoch, envelopes}` (add for the current epoch, or rotate to current+1) · `GET /zones/{id}/keys/mine` |
| Entries | `POST /zones/{id}/entries` (batch ≤ 100, `meta_ct` ≤ 4 KB, `thumb_ct` ≤ 64 KB, must use the current epoch, idempotent by entry ID) · `GET /zones/{id}/entries?since=seq&limit=&thumbs=` (includes tombstones) · `DELETE /zones/{id}/entries/{entry_id}` (source user or owner) |
| Requests | `POST /requests {entry_id, listed?: {zone_id, source_device}}` · `GET /requests?role=incoming\|outgoing&active=` · `GET /requests/{id}` · `POST /requests/{id}/ack` (source; returns the requester's address) · `POST /requests/{id}/decision {accept}` · `POST /requests/{id}/status {status, detail?}` |

Request statuses: `pending → acked → (needs_tap | accepted) → transferring → done`, plus the final states `denied`, `failed` (either side may cancel) and `offline` (no ack within `SZ_ACK_TIMEOUT_MS`, default 15 s).

### 6.2 WebSocket `/api/v1/events`
Used only while an app is visible or the persistent service is running. Connect with the bearer header and `?since=<last cursor>`. The first frame is `{"type":"hello","head":N,"resync":bool}` (`resync` means the cursor is older than the 30-day log: refetch over REST). Then come `{"type":"event","event":{cursor, kind, zone_id, payload, at}}` frames with kinds `entry_added`, `entry_deleted`, `roster_changed`, `zone_updated`, `keys_updated`, `request_incoming`, `request_updated` and `device_changed`. Events with cursor 0 are passed on live only and can't be replayed (§14). Zone events go to all members; request and device events go to the affected users. Device events carry `needs_key` (seal the zone key for this device) or `rotate` (rotate the epoch). The server pings every 30 s and closes the stream when the session is revoked.

### 6.3 Request flow

```
Requester R                    Server                        Source S (phone, asleep)
  │ POST /requests {entry} ──►  │ check R in zone (server roles)
  │                             │ push {request_id} via ntfy ─► ntfy app ─► ShareZonePushService
  │                             │                                │ startForegroundService(TransferService)
  │                             │ ◄── POST /requests/{id}/ack ───│ (within 15 s, else status=offline → R fails fast)
  │                             │                                │ verify R's cert + roster; apply policy:
  │                             │                                │   own zone → auto; other user → notify & ask;
  │                             │                                │   Wi-Fi-only / low battery → defer or deny
  │ ◄──── request.updated ───── │ ◄── decision ──────────────────│
  │ ◄════════ iroh connect (S dials R's NodeId: LAN → hole-punch → relay) ═════════│
  │   ALPN "sharezone/xfer/1": R sends {request_id, offset}; S streams bytes; R verifies BLAKE3
  │                             │ ◄── status=done ───────────────│ stop FGS
```

- **Source dials requester.** The requester is online by definition, and the source already holds the request context.
- **Approval prompt:** S shows a notification with Allow and Deny. Tapping it is a legitimate start of a foreground service even without the battery exemption.
- **Denied FGS start** (no exemption, and the raise-to-foreground step didn't help): S posts a "Tap to share *name* with *device*" notification and acks with `status=needs_tap`. R sees "waiting for the other device" instead of an immediate failure.

**As built (M4).** A source learns of a request three ways: the push message `{"t":"req","id":…}`, a `request_incoming` event on the open WebSocket, or the list of incoming requests when the app becomes visible. All of them end in the same `serve(request)` in the core, which a per-request guard makes idempotent. `serve` acks, verifies the requester against the zone's verified roster, checks that the local file still exists and isn't deleted, then applies the policy. Wi-Fi-only (on a metered network) and low battery (≤ 15 % and not charging) **refuse** rather than defer: the request ends `failed` with a reason the requester shows ("the other device only sends files on Wi-Fi", "the other device's battery is low"). A refused or declined request can simply be retried. "Ask" returns `needs_decision`; the app shows a high-priority notification with Send and Decline plus a card in the app, and `decide(request, yes)` continues or posts `denied`. The requester polls the request every 3 s (and immediately on `request_updated` events), shows `offline` / `denied` / `needs_tap` as messages, and gives up after 3 minutes without progress. Opening a second request for an entry that already has an open one (409) first closes the stale one.

### 6.4 Transfer details
- Single QUIC stream per file. The header carries `request_id`, `offset` and the expected size, then raw bytes follow.
- **As built (M4):** ALPN `sharezone/xfer/1`, the source dials. Control messages are JSON with a 4-byte big-endian length (at most 16 KB): S→R `Hello{v:1, request_id}`; R→S `Ready{offset}` or `Refuse{reason}`; S→R `Header{size}`, then the bytes and a stream finish; R→S `Outcome{ok, detail}` after hashing the whole file. Both sides check that the remote iroh id is the device the request names (the iroh secret key is the device key, so the node id is the device id). Partial files live in `<download dir>/.sharezone-partial/<entry>.part`; a hash mismatch deletes the partial so the retry starts over. The final name is sanitised and made unique (`name (2).ext`), and the core remembers where each entry was saved (`downloads` table, pruned after 30 days) so the listing can say "on this device". The engine reads through a `FileOpener` (Android: a content URI or path opened as a file descriptor; desktop and tests: `PathOpener`) and writes to a plain directory; Android then moves the file into `Download/ShareZone/` through MediaStore.
- **Addresses (M4):** each device publishes its iroh direct addresses with `PUT /devices/me/addr` when it goes online and when they change; the server returns the requester's address in the ack. Relay: the server origin (Caddy routes `/relay`). No address lookup service and no `NsdManager`: on a LAN, iroh's own direct addresses already connect (tested on the phone), so the planned discovery module is dropped unless a network shows otherwise.
- **Resume:** if the connection drops, R re-requests with `offset = bytes_received`, and S seeks and continues. The final BLAKE3 hash is checked over the whole file.
- **Auto-pull:** a device subscribed to a zone requests new entries itself, through the same flow and subject to its own Wi-Fi and battery policy. **As built (M5):** a per-zone switch (`zone_prefs.auto_pull`) that only takes entries created after it was switched on, from other devices, not yet downloaded; each download attempt is counted (`pull_attempts`), so a failing entry is retried at most 3 times, 10 minutes apart. It runs after every sync: on the desktop while the app runs, on Android after each sync while the app is open, and from stay-connected mode where Android lets it start the transfer service from the background (when it refuses, the attempt waits for the next chance; not yet checked on a device).
- **GPS stripping option:** when enabled, S removes GPS data from JPEG files on the fly. The metadata then advertises a "stripped" variant hash, computed before streaming. **As built (M5):** JPEG only (HEIC and MP4 are sent as they are). The EXIF GPS IFD in the first 256 KiB is zeroed in place (values, entries and the pointer), so the size doesn't change and the rest of the file streams untouched (`gps.rs`). The decision is made when a file is hashed: the device setting, or any zone this device publishes to whose owner turned on "remove location data" (`strip_gps_default`; a device that publishes to several zones then strips for all of them). The local file remembers `gps_stripped`, and serving re-checks the stripped hash before sending.
- **Edited files (M4/M5):** the source re-hashes the file before it accepts a request (only where reading is cheap: by path on the desktop and in tests); a file edited since it was shared is refused with "the file changed on the other device since it was shared" instead of sending other bytes.

---

## 7. Android app

> **Since the app works without accounts** ([ACCOUNTLESS.md](ACCOUNTLESS.md)), the parts below about the server, requests and devices describe the version before that. Detection, the workers and the setup check are the same. What is different:
> - `sharezone-ffi` has one object, `ShareZone`, over the `Hub` that the desktop app uses, too. Its data is in `files/zones`; its storage key is wrapped by the Android Keystore. Rust asks the app for three things: opening a `content://` file, keeping a finished download in MediaStore, and whether the connection is metered or the battery low.
> - `Awake` (`ShareZoneApp.kt`) decides when the phone is connected: as long as something holds it (the screen, the transfer service, a worker, a knock, stay-connected mode). There is no WebSocket client in Kotlin any more.
> - `TransferService` runs while a file is on its way or a question or an invitation is open. Making a link and then switching to a messenger to send it therefore works.
> - Workers keep their old class names, since WorkManager still has jobs of the old version after an update.
> - A tapped or scanned `sharezone:` link opens a page that says what the link does. Joining takes another tap.
> - `CoreTest` runs the app on the real core, on the JVM: `gradle :app:testDebugUnitTest -Psz.ffi=<folder with libsharezone_ffi.so for this computer> -Psz.server=<sharezone-server>`. Without the two it is skipped.
> - The recovery phrase can't be captured in screenshots (`FLAG_SECURE`), and is marked as sensitive when it is copied.

### 7.1 Modules
Planned: `app` (Compose UI, navigation) · `core-ffi` (generated UniFFI Kotlin plus `.so` files per ABI, built with cargo-ndk; about 10.5 MB per ABI with iroh) · `detect` (workers) · `transfer` (TransferService, UIDT jobs) · `push` (UnifiedPush connector 3.x) · `discovery` (NsdManager into the core).

**As built in M3:** one Gradle module, `android/app` (package `dev.sharezone`), split by file rather than module until M4 makes the split pay off: `ShareZoneApp.kt` (core lifecycle, server choice), `KeystoreSeedWrapper.kt` (AES-GCM Keystore key wraps the device seed through the core's `SeedWrapper` callback), `Media.kt` (MediaStore scan, reconcile, hashing by file descriptor, WebP thumbnails ≤ 20 KB), `Work.kt` (workers), `AppViewModel.kt` / `Ui.kt` / `MainActivity.kt` (Compose UI), `ShareActivity.kt`. The UniFFI Kotlin and `libsharezone_ffi.so` are generated by `tools/build-android.sh` and not checked in. `compileSdk` is 37.1 (AndroidX now requires it), `targetSdk` 36, `minSdk` 29, arm64 only.

**M4 adds** `Transfers.kt`: notification channels (transfers, requests, received), the `FdOpener` for the core, network and battery conditions, UnifiedPush registration, `SzPushService`, and `TransferService` (FGS `connectedDevice`; serve, decide, download and cancel actions; one wake lock while jobs run; a throttled progress notification; stops 10 s after the last job). The view model keeps the core's WebSocket client running while the app is visible.

### 7.2 Background layer

| Component | Trigger | Mechanism | Job |
|---|---|---|---|
| `MediaIndexWorker` | MediaStore change | Unique one-time WorkManager job with `addContentUriTrigger(descendants)` on Images and Video (and Files when All files access is on); ~3 s update delay, ~45 s max; re-enqueued in `finally` | Check access (full or partial). Compare `getVersion`, then query `generation_modified > cursor` per volume and de-duplicate by `(volume, _ID)` (`DATE_ADDED` on API 29). Not `generation_added`: pending items, such as screenshots, are published later and would be missed (found in M0). Classify by `RELATIVE_PATH` / bucket, write to the local index, enqueue sync |
| `MetadataSyncWorker` | Index changed | WorkManager, any network, backoff | Make a thumbnail, encrypt metadata and thumbnail, batch-POST |
| `CatchUpWorker` | Every process start (M3) | Unique one-time WorkManager job, no constraints | Run the delta once. WorkManager re-creates its jobs when it thinks the app was force-stopped (also after updates), and a content trigger that had already fired is lost with them: on a Pixel the change that started the process was never indexed until this was added. The cursor makes it one query when idle |
| `SafetyNetWorker` | Every 3 h | Periodic WorkManager | Re-run the delta; **reconcile deletes** (indexed IDs missing from MediaStore lead to `DELETE /entries`); delete share-sheet copies whose entries are gone or expired (M5); re-arm triggers |
| `ContentObserver` | App visible | Live observer | Instant UI updates; `NOTIFY_DELETE` speeds up delete propagation |
| `SzPushService` | ntfy message | UnifiedPush `PushService` plus `RAISE_TO_FOREGROUND` | Decode `request_id`, start `TransferService` (try/catch; refused → tap-to-share notification and `needs_tap`) |
| `TransferService` | push / user / persistent mode | FGS `connectedDevice\|dataSync`; Wi-Fi lock and wakelock; `onTimeout` handled | Ack, authorize, apply policy, serve through iroh |
| `PresenceService` | user setting "persistent" | Long-lived `connectedDevice` FGS with a permanent notification and an open WebSocket | Replaces the push wake on devices whose maker kills ntfy. **As built (M5):** "Stay connected" on the health screen; restarted after boot and app updates (`BootReceiver`); serves requests, syncs on zone events and runs auto-pull |
| User download | tap | `TransferService` (M4; a UIDT job may replace it if Android starts refusing the FGS from a tap) | Receive through iroh into app storage, then move to `Download/ShareZone/` via MediaStore; detection skips that folder so received files are never re-published |
| Share-sheet target | `ACTION_SEND(_MULTIPLE)` | Activity | Pick a zone and publish an entry to that zone only. M3 copies the file to `files/shared/` (URI grants expire before a later request could be served) and skips it when this device already publishes the same bytes to that zone |
| Discovery | — | Dropped in M4: iroh's direct addresses, published to the server, connect on a LAN (§6.4) | — |

**Detection notes**
- Index only items with `IS_PENDING=0` and not trashed. De-duplicate by `(volume, _ID)` and by BLAKE3 hash, so a copied or re-saved file doesn't appear twice. An already-indexed `_ID` whose `generation_modified` changes is an edit, and edits are ignored by design.
- Under Android 14+ **partial media access**, new photos are invisible, so the health screen flags it and asks for full access.
- The **opt-in All files access** toggle widens the trigger and query to `MediaStore.Files` under `Download/`. M0 verified that other apps' PDFs, ZIPs and APKs then appear in ordinary `MediaStore.Files` queries.

### 7.3 Onboarding and health screen
A permission checklist that's re-evaluated on every resume:
- media access (full or partial)
- notifications
- battery "Unrestricted" for ShareZone, with a direct `ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` request
- battery "Unrestricted" for ntfy (guided, with OEM-specific instructions chosen by `Build.MANUFACTURER`, in the style of dontkillmyapp)
- ntfy installed and registered
- optional: All files access, location access for EXIF
- later: local-network permission (Android 17 / API 37)

**As built (M5):** `Health.kt`, reached from a "Check setup" card on the home screen (shown while something needs attention) and from the Devices screen. It checks media access (full or partial), notifications, the battery exemption for ShareZone (direct request), the push app (installed, registered, and its own battery exemption, opened in its app settings), and offers the optional All files access and Stay connected switches. Maker-specific advice is picked by `Build.MANUFACTURER` (Xiaomi, Samsung, Huawei/Honor, OnePlus/Oppo/Realme, Vivo) with a link to dontkillmyapp.com. Location access for EXIF isn't requested: the app never reads GPS data, it only removes it.

### 7.4 Per-device settings
Request policy (auto in own zones · always ask · always auto) · Wi-Fi-only transfers · pause on low battery · presence mode (push / persistent) · All files access toggle · strip GPS (default off; zones can override) · auto-pull per zone. All built by M5; the zone screen also has the zone admin for owners (rename, change roles, remove members with a confirmation, expiry, "remove location data" for the whole zone).

---

## 8. Server data model (SQLite)

```
users(id, username, pw_hash, role, disabled, created_at)
invites(token_hash, created_by?, role, zone_id?, zone_role?, created_at, expires_at, used_by?, used_at?)
devices(id=pubkey hex, user_id, name, platform, state[pending|active|revoked], cert_json?, created_at, last_seen)
challenges(id, user_id, device_id, nonce, expires_at)          -- login challenges, 2 min
sessions(token_hash, user_id, device_id, created_at, last_used) -- dropped after 90 days unused
push_endpoints(device_id, url, p256dh, auth, updated_at)
device_addrs(device_id, json, updated_at)
zones(id, name, created_by, expiry_days=7, strip_gps_default=0, auto_join_new_devices=1, current_epoch, created_at)
zone_members(zone_id, user_id, role[owner|member|viewer])
zone_pending(zone_id, user_id, role, created_at)                -- redeemed zone invites awaiting add_member
zone_devices(zone_id, device_id, allowed)                       -- explicit add_device / remove_device
roster_ops(zone_id, seq, json, hash, created_at)
zone_keys(zone_id, epoch, device_id, envelope, created_at)
entries(id, rev, zone_id, source_device, epoch, meta_ct, thumb_ct?, created_at, expires_at, deleted)
requests(id, entry_id, zone_id, requester_device, source_device, status, detail?, created_at, updated_at)
events(cursor, kind, zone_id?, user_id?, payload, at)            -- WebSocket catch-up, pruned after 30 days
```

With `SZ_LISTS=devices`, `entries`, `requests` and `device_addrs` are empty on disk and shadowed by tables in memory (§14). Deleted rows are overwritten (`secure_delete`), and the janitor empties the write-ahead log.

Migrations are numbered SQL batches tracked in `PRAGMA user_version`. Tokens are stored only as SHA-256 hashes. A janitor runs every 10 minutes: it removes expired entries, challenges and old events, sessions and invites, and moves stuck requests to `offline` or `failed`.

`zone_members` is used for server-side API authorization; `roster_ops` is the cryptographic source of truth that clients verify. They have to agree, and clients warn if they don't.

---

## 9. Deployment (Pi)

- `deploy/compose.yaml` (project `sharezone`, files in `~/sharezone` on the Pi): `caddy` on 127.0.0.1:62549 routes `/api/*` to `server:8080` and everything else to `relay:3340` (iroh relay, `--dev` behind the tunnel). `ntfy` runs on 127.0.0.1:62550 with `auth-default-access: deny-all` and the declarative ACL `*:up*:rw`, so only UnifiedPush topics work and no ntfy accounts exist. Volumes `server-data` and `ntfy-data` live under Docker's data-root on the RAID. The server posts to ntfy over the Docker network (`SZ_PUSH_REWRITE=https://push.flander.dev=http://ntfy:80`), never through Cloudflare, which 403s script User-Agents.
- The server is the published image `ghcr.io/flanderdev-nsfw/sharezone-server` (arm64 and amd64): `debian:trixie-slim` plus the prebuilt binary, running as a non-root user (10001:999, which owns the files on the volume). `.env` next to `compose.yaml` holds the version (`SZ_VERSION`). Until 0.4.1 the Pi built its own image around a copied binary.
- Deploy: `SZ_DEPLOY_HOST=<host> deploy/deploy.sh` pulls the image of the current version there, copies the setup, writes `.env` and runs `docker compose up -d`. For an unreleased server: `tools/build-server.sh arm64`, then `deploy.sh --local` builds an image tagged `local` over there. Back to an older version: the same with its number in `.env` (0.4.2 or later).
- Server config is environment-only: `SZ_BIND`, `SZ_DB`, `SZ_PUSH_REWRITE`, `SZ_ACK_TIMEOUT_MS`, `SZ_SETUP_INVITE_FILE`, `SZ_LOG`, `SZ_LISTS` (`server` or `devices`, §14; set it in `.env`, `deploy.sh` keeps it).
- Cloudflare public hostnames (already configured): `sharezone.flander.dev → http://127.0.0.1:62549` (API, events, `/relay`) and `push.flander.dev → http://127.0.0.1:62550`. Use `127.0.0.1`, not `localhost`, because of the IPv6 lesson from Nextcloud.
- Respect Cloudflare's limits: small JSON or blob bodies (well under 100 MB), WebSocket heartbeats, and reconnect handling. The relay carries live QUIC-over-WebSocket. Cloudflare's terms on bulk relay traffic are accepted as a risk for now (§2) and should be revisited if relay volume grows.
- Later: a UDP port forward for STUN or the iroh address-discovery service on the Pi to improve hole-punching.

**Build environment** (Linux x86_64, no root needed). Rust stable via rustup. A per-machine `~/.sharezone-env`, not in the repo, which every build script sources, sets up the rest:
- Android (`tools/build-android.sh [--release] [--install]`): JDK 21, Gradle 9.x, Android SDK (platform 37.1 to compile, 36 as target; build-tools 36) with NDK 30, and `cargo-ndk`; it exports `JAVA_HOME`, `ANDROID_HOME`, `ANDROID_NDK_HOME` and `PATH`. Release builds are signed with a keystore whose path and passwords live in a properties file outside the repo (`-Psz.signing` overrides it).
- Server (`tools/build-server.sh <arm64|amd64|all>`, which sources `tools/build-env.sh`): `cargo-zigbuild` with a Zig release unpacked in `~/opt/zig`.
- Desktop (`tools/build-desktop.sh`, `tools/install-desktop.sh`): GPUI needs the X11/Wayland, xkbcommon and fontconfig libraries. Without the `-dev` packages it still builds with `RUST_FONTCONFIG_DLOPEN=on` (fontconfig loaded at runtime) and `LIBRARY_PATH` pointing at a folder with a `libxkbcommon-x11.so` link to the runtime library.
- Debug builds install as `dev.sharezone.debug` ("-debug" version suffix) next to the release app. The build script deletes the extra `libiroh*.so` files cargo-ndk copies, keeping only `libsharezone_ffi.so`, and fails when Gradle fails.
- Tests against a throwaway local server: `SZ_BIND=127.0.0.1:8080 SZ_DB=… SZ_SETUP_INVITE_FILE=… sharezone-server`, with `cargo run -p sharezone-core --example devsim` as further devices (`download`, `serve`, `policy` exercise transfers). For a push wake, add `SZ_PUSH_REWRITE=https://push.flander.dev=http://127.0.0.1:62550` and tunnel the Pi's ntfy to that port. Never against production.

### 9.1 Pipeline and releases

GitHub Actions, only with GitHub's own actions, each pinned to a commit; downloaded tools are pinned by version or checksum.

- **`ci.yml`**: all tests (protocol, cryptography, core, server, desktop) for every push to `main` and every pull request.
- **`release.yml`**: a tag `v<version>` runs the tests, builds everything with the same scripts as above and publishes a GitHub release with `SHA256SUMS`, or nothing at all if one part fails: server (the image, tagged `<v>` and `latest`, and `sharezone-server-<v>.tar.gz` with the Docker setup), Android (`ShareZone-<v>.apk`), desktop (`ShareZone-<v>-linux-x86_64.tar.gz`, `ShareZone-Setup-<v>.exe`), and `THIRD-PARTY-NOTICES.txt` (`tools/third-party.py`). Started by hand it only builds. Each image is started and checked on a machine of its own processor type (`tools/test-server-image.sh`) and published right before the release; the tags `<v>-arm64` and `<v>-amd64` are its two halves.
- **Making a release:** raise the version in `Cargo.toml` and `android/app/build.gradle.kts` (with `versionCode`), add its section to `CHANGELOG.md` (`tools/version.sh v<version>` checks all three), push, then push the tag `v<version>`. If a download fails on GitHub's side, "Re-run failed jobs" continues with what is already built. Deploy from the published files: `deploy.sh` in the server archive, `tools/install-desktop.sh` in the Linux archive, `adb install -r` for the APK.
- **Signing key:** repository secrets `ANDROID_KEYSTORE_BASE64` and `ANDROID_SIGNING_PROPERTIES`. The APK is built unsigned; a separate job signs it with nothing but the Android SDK's tools (`tools/sign-android.sh`), so no dependency of the build ever runs next to the key. The script refuses any certificate but the one phones already know. The Windows installer isn't signed (§12.6).
- **No automatic deploy:** the pipeline has no access to the Pi. Rolling out stays a step for a person: unpack the server archive and run `SZ_DEPLOY_HOST=<host> ./deploy.sh`; unpack the Linux archive and run `tools/install-desktop.sh`; install the APK over the old one.

---

## 10. Milestones

| # | Milestone | Done when |
|---|---|---|
| **M0** ✅ | **Spikes** (de-risk). Done 2026-12-12, all passed: [SPIKES.md](SPIKES.md) | (a) iroh relay on the Pi reachable through the Cloudflare tunnel; two devices on different networks connect through it. (b) A UniFFI and Gobley "hello" in an Android app calling async Rust. (c) Device test: All files access shows non-media `Download/` files in `MediaStore.Files`. (d) ntfy plus connector 3.x wakes a sleeping test app and starts a foreground service (with and without the battery exemption) |
| **M1** ✅ | **Server core**. Done 2026-12-12: 3 integration tests plus a smoke test on the Pi through the real ntfy | Invites, accounts, sessions, devices, zones, roles, entries and requests API; WebSocket events; SQLite migrations; docker compose deployed on the Pi |
| **M2** ✅ | **Core crate**. Done 2026-12-13: 16 crypto tests, 4 store tests and 2 end-to-end tests against a real server, all passing on the host and on the phone (arm64 Android) | Crypto (device keys, certificates, roster log, zone keys, metadata AEAD); API client; local index; tests |
| **M3** ✅ | **Android detection and listing**. Done 2026-12-13: tested on a Pixel 10 Pro against a local server with a simulated second device (`examples/devsim.rs`): sign-in and approval by code, background detection (also after the process was killed), publish both ways with thumbnails, delete propagation, share target, auto-share toggle, admitting a second user | Workers, metadata sync, thumbnails, zone listing UI, share-sheet target, delete propagation, expiry |
| **M4** ✅ | **Transfers**. Done 2026-12-13: 2 end-to-end tests against a real server (own device without a prompt, name clash, resume, corrupt partial, ask yes/no for another user, always-auto, Wi-Fi-only refusal, deleted file, offline source failing fast) and on a Pixel 10 Pro against a local server with simulated devices: download from a laptop, push wake of the closed app through the real ntfy, ask notification Send and Decline | iroh endpoint in the core; **WebSocket event client** in the core (requests need it, §11); TransferService; push wake; ack and offline timeout; policies (own-zone auto, ask, Wi-Fi-only, low battery); resume; downloads saved via MediaStore. The core's transfer engine reads and writes through a **source/sink abstraction** so the desktop (M6b) can serve a file by path and save to a folder, while Android serves a content URI or its share copy |
| **M5** ✅ | **Polish**. Done 2026-12-13: core unit tests for GPS stripping (both byte orders, junk left alone, hash of the stripped bytes), auto-pull candidates and stale share copies; an end-to-end test (a stripped photo arrives without its latitude, same size, image data untouched; sign-out revokes the device and the owner's phone rotates the zone key); the desktop test's auto-pull step | Onboarding and health screen, OEM guidance, presence-mode switch, auto-pull, All files access toggle, GPS stripping (§6.4); zone admin: remove members, change roles, rename zones (both apps); sign-out revokes its own device, and owners rotate a zone's key when a member's device is revoked (§11) |
| **M6a** ✅ | **Desktop detection and listing** (§12; independent of M4). Done 2026-12-13: 7 unit tests, 2 watcher integration tests on temp folders, a Secret Service test, and the app driven end to end against a local server with simulated devices (§12.5) | GPUI app with tray and autostart, inotify on the XDG Pictures/Videos/Download folders, Secret Service key storage, listing and publishing, approval by code + fingerprint |
| **M6b** ✅ | **Desktop transfers** (§12.4). Done 2026-12-13: an end-to-end test of the engine against a real server (§12.5) | Serve and receive through iroh, request notifications, downloads to `Download/ShareZone/`, suspend/resume, file-manager context-menu entry |
| **M7** 🟡 | **Desktop on Windows** (§12.6). Built 2026-12-15: the same test suites pass as Windows binaries under Wine, and the app and its installer were driven there against a local server. **Not yet run on a real Windows PC** | Platform layer for Windows (tray, toasts, Credential Manager, file ids, cloud placeholders, suspend), cross-build from Linux, per-user installer |

---

## 11. Risks and open questions

| Risk | Mitigation |
|---|---|
| Relay through the Cloudflare tunnel is slow (≈1 MiB/s, M0) | Most transfers go direct (IPv6 helps a lot); add STUN or a UDP forward later for IPv4-only peers |
| Cloudflare terms or limits on relay traffic | Relay should be rare; later a port forward or VPS |
| OEM battery killers (Xiaomi, Samsung, Huawei, OnePlus) kill ntfy or ShareZone | Health screen, OEM guidance, persistent presence mode |
| `RAISE_TO_FOREGROUND` not honoured by the ntfy version or platform | Verified working on GrapheneOS (Android 17) from deep Doze in the restricted bucket; OEM ROMs untested. Keep the battery exemption and tap-to-share fallback |
| UniFFI breaking changes per minor version | Pin uniffi; build with cargo-ndk plus `uniffi-bindgen --library` (Gobley is stale, pinned to uniffi 0.29.4) |
| Android 16 job quotas also counting FGS-adjacent jobs | Serve from a plain foreground service, not from a WorkManager job |
| Android 17 local-network permission | Request it in onboarding before targeting API 37 |
| Duplicate entries (re-saves, copies) | De-duplicate by hash; ignore `generation_modified` |
| Roster and server-membership disagreement | Clients trust the roster and surface the mismatch |
| The 6-digit link code has ~20 bits, so a malicious server could grind a device key that matches it | Done in M3: the Devices screen scans the QR code (full device id); the typed code only confirms a device the user can see. Without a camera (desktop, M6a) the code is compared together with a 64-bit fingerprint (§5.1) |
| The zone's auto-join flag is a server setting, so a client can't tell whether a new device of a member needed an `AddDevice` | Clients admit certified devices of members unless the roster removed them; consider moving the flag into the roster |
| An old-epoch envelope whose sender was since revoked can't be authorized by a device that never saw it | Rare: rotation on revocation re-seals the current key; entries from that epoch show "no key" |
| Device key seed is stored in the core's SQLite file | Done in M3 on Android: wrapped with a Keystore AES-GCM key (plain seeds are migrated). Done in M6a on the desktop: wrapped with a key from the Secret Service (§12.1); plain only as a fallback the status strip flags |
| TLS to the server uses rustls with ring, which has no post-quantum key exchange (rustls deprecates it for that reason) | Contents are E2E encrypted anyway; iroh uses ring too. Revisit with PQ TLS later |
| ~~No WebSocket event client in the core~~ | Done in M4: `events::run` keeps the stream open while the app is visible (cursor in the store, 75 s silence timeout, backoff up to 60 s); entry, roster, key and zone events trigger a sync, request events wake transfers |
| Transfers through the relay are untested since M0 (the local test server has no relay) | 0.4.1 is on the phone and the desktop since 2026-12-15; test a download over mobile data against production |
| A release older than 0.4.0 next to a debug build re-publishes the debug build's received files (found in M4 testing) | 0.4.0 skips `Download/ShareZone/`, and the phone runs 0.4.0 since 2026-12-13 |
| ~~Copies made by the share target in `files/shared/` are never removed~~ | Done in M5: the safety net deletes copies whose entries are deleted or expired (an entry whose listing was already pruned counts as expired 31 days after it was created) |
| GPUI releases break their API (0.3.0 was the first standalone release, 2026-12-09) | Pin it exactly; the desktop engine has no GPUI dependency, so the UI layer could be replaced |
| Plain GNOME has no tray host | Without one, closing the window quits and autostart shows the window (§12.1) |
| ~~Sign-out only ends the session on the server: the device stays "active" in the device list although its key was wiped~~ | Done in M5: sign-out revokes its own device (the server already allowed it), which ends the session; the server tells the zones (`device_changed` with `rotate`), and an owner's device that sees the event rotates the zone key (owner devices wait 0–7 s, picked from their id, and skip if another one already rotated; if two still rotate at once, the server keeps the first key for the epoch and the other device adopts it instead of its own, a bug in `rotate_key` that this exposed and that a test now covers). Until an owner device is online, the revoked device could still decrypt new entries' metadata if it kept a copy of the key (it doesn't: its database is wiped) |
| An unmounted watched folder could look like mass deletion | Missing folders are never reconciled (§12.2) |
| A device approved after a zone exists got its key only at the approver's next sync, so it couldn't publish (found on the phone in M3) | Fixed: approving a device hands over the keys of every zone right away (best effort; any later sync retries) |

---

## 12. Desktop app (Linux, M6; Windows, M7)

Planned 2026-12-13; **M6a implemented 2026-12-13** (results and what's left in §12.5). Same core, same server, same zones as Android; only detection, key storage, background model and UI differ. **Since 2026-12-25 the desktop app works without accounts** (§15): what this section says about signing in, approving devices, the roster and `state.db` describes the version before. Not part of the MVP (§2). It is split so the half without transfers can start before M4.

### 12.1 Decisions

| Area | Decision |
|---|---|
| Platforms | Linux x86_64 (aarch64 builds for free), Wayland and X11, GNOME and KDE as the tested desktops. Windows followed as M7 (§12.6); no macOS |
| UI toolkit | **GPUI from crates.io, pinned exactly** (`=0.3.x`; 0.3.0 was the first release from the standalone `zed-industries/gpui` repo, 2026-12-09, and releases carry breaking changes). Plain GPUI plus a few own widgets; the text input is adapted from GPUI's input example. No `gpui-component` until it has a release for the pinned GPUI |
| Crate | `desktop/` = crate `sharezone-desktop` in the workspace. Its library (`engine/`: settings, watching, scanning, thumbnails, key storage, sync loop; `platform.rs`: single instance, autostart, notifications) has **no GPUI code** and is tested on its own; the binary (`main.rs`, `ui/` with the screens, text input and tray) sits on top. Uses `sharezone-core` directly, no FFI |
| Process model | **One process**: window (GPUI's own executor), tray icon (own thread) and background engine (its own tokio runtime; the UI awaits tokio `JoinHandle`s and `watch` receivers, which work on any executor). Closing the window keeps it running; Quit is in the tray menu. Single instance through a socket in `$XDG_RUNTIME_DIR`: a second launch shows the running window (or hands over files to share) and exits |
| Start at login | **XDG autostart** entry (`~/.config/autostart/dev.sharezone.ShareZone.desktop`, `--background`), on by default after setup, toggle in settings, rewritten at each start so it follows the binary. Not a systemd user service: the tray and keyring need the graphical session anyway |
| Tray | StatusNotifierItem via `ksni` 0.3, icon drawn in code (teal, amber when paused or the server has a problem; tooltip says why). Menu: Open, Sync now, Pause sharing for 1 hour / Resume sharing, Quit. Plain GNOME has no tray host without the AppIndicator extension (Ubuntu and Zorin ship it): then closing the window quits (there would be no way to quit otherwise), and autostart opens the window instead of starting hidden |
| Device key | The core's `KeyWrapper` (§5) implemented with a random 256-bit key kept in the **Secret Service** (`oo7`, which also speaks the secret portal; one item per server) and **XChaCha20-Poly1305** (already in the workspace). The keyring is first touched at sign-in, and the item is deleted on sign-out. A locked keyring waits for unlock (2 min); no Secret Service at all falls back to the plain seed with a warning on the health strip; `--no-keyring` forces that. A seed that is already wrapped is never silently re-created: the app reports the error instead |
| Files and settings | State `$XDG_DATA_HOME/sharezone/state.db`; server URL in `$XDG_CONFIG_HOME/sharezone/server`; settings (watched folders, autostart, notifications) in the core's kv table; log `$XDG_STATE_HOME/sharezone/sharezone.log` (one rotation at 5 MB), **never file names** (counts and error kinds only, as on Android; watcher errors are logged by kind because they carry paths). `SHAREZONE_HOME=<dir>` keeps a whole separate profile under one folder, including its own `Pictures`/`Videos`/`Download`, and never touches autostart: used for tests |
| Watched folders | Default: the XDG **Pictures, Videos and Download** folders, read from `user-dirs.dirs` so localized names (`Bilder`, `Downloads`, …) work. Users add or remove folders. `Download/ShareZone/` (where M6b saves received files) is always excluded |
| Sharing by hand | Drag files onto a zone, or "Add files…" (portal file chooser). Shared **by path, not copied** (disks are big, and a moved or deleted file just withdraws the entry); skipped when this device already publishes the same bytes there. `sharezone --share FILE…` (or bare file arguments, as the launcher's `%F` passes them) hands the files to the running instance, which asks for the zone |
| Approving devices | A desktop has no camera, so it approves by comparing the 6-digit code **and a 16-hex-digit fingerprint** (64 bits of the device id) that both screens show, which closes the link-code grinding gap (§11) for this path. New desktops themselves show a QR code for the phone to scan, as on Android |
| Notifications | `org.freedesktop.Notifications`: own new device waiting for approval (M6a); incoming requests with Accept/Deny actions (M6b). Off switch in settings |
| Distribution | `tools/build-desktop.sh` plus `tools/install-desktop.sh [--uninstall]` (user-local: `~/.local/bin/sharezone`, a launcher with a "Share files…" action, the icon; the app manages autostart itself). No Flatpak or AppImage in M6; Flatpak later (needs folder permissions, SNI and the secret portal) |
| Async runtimes | GPUI's Linux platform pulls in `oo7` with async-std, and a crate can't have both runtime features. So `oo7` and `ksni` use their **async-io** features (also keeping GPUI's own zbus off tokio); their futures run on any executor |
| Fonts | GPUI's `.SystemUIFont` alias doesn't resolve on Linux: the UI asks GNOME (`org.gnome.desktop.interface font-name`, `monospace-font-name`), then fontconfig |

### 12.2 Detection

The desktop has no MediaStore, so the core's `(volume, media_id)` identity is filled in from the filesystem:

- `volume` = `fs:` + a random id per watched folder (kept in kv); `uri` = the absolute path.
- `media_id` = the first 8 bytes of BLAKE3 over `(st_dev, st_ino, birth time)`. It survives renames and moves within a filesystem and doesn't collide when an inode number is reused. Without a birth time (some filesystems), `(st_dev, st_ino)` alone.
- `added_at` = birth time (`statx`), else the first time it was seen. The publish rule is unchanged: only files added after a zone was joined or re-enabled are published (§7.2).
- A rename keeps the entry and its published name (renames are ignored, §2), but the stored path must follow it. **Core change:** `record_detected` updates `uri` when a known file turns up at a new path.

Live detection uses inotify (`notify` 9, recursive) on the watched folders:

| Event | Action |
|---|---|
| `IN_CLOSE_WRITE`, `IN_MOVED_TO` | Candidate; processed once nothing happened to it for 2 s and its size and mtime are unchanged a second later |
| `IN_CREATE` on a directory | Watch it, and scan it (files can land before the watch exists) |
| `IN_DELETE`, `IN_MOVED_FROM` | Reconcile that folder 4 s later (below), which withdraws published entries of files that are really gone. The delay lets the matching `IN_MOVED_TO` of a rename update the path first, so renames never withdraw anything |
| `IN_Q_OVERFLOW` | Full catch-up walk |

Skipped: hidden files and folders, symlinks, empty files, and in-progress names (`.part`, `.crdownload`, `.download`, `.tmp`, `~`, editor swap files). Browsers rename a finished download to its real name, which arrives as `IN_MOVED_TO`. In Pictures and Videos only image and video files count; in Download every file does.

Classification by path, then type: a `Screenshots` folder (also its localized names, e.g. `Bildschirmfotos`) gives `screenshot`; `Screencasts` gives `screen_recording`; anything under the Download folder gives `download`; otherwise `photo` or `video` by MIME type (from the extension).

**Catch-up walk** (at start, after resume from suspend, after an inotify overflow, and every 3 h): walk the folders with `stat` only, record files added since the last walk minus 5 minutes (never earlier than the folder's baseline, the time it was first walked), and update paths of known files (renames while not running). Resume is noticed without D-Bus in M6a: the wall clock jumping ahead of the monotonic clock by more than 30 s. Then **reconcile**: `stat` every indexed live file at its stored path; missing ones are deleted. The walk runs first, so a file renamed while the app was closed is found again before reconcile could drop it. The first run only sets the baseline, like Android: existing files are never published.

Safety rules:
- A watched folder that is **missing or unmounted** is skipped, and its files are **not** reconciled, so an unplugged disk never withdraws a whole zone.
- If inotify runs out of watches (`ENOSPC`), that folder falls back to a walk every 5 minutes, and the health strip explains the `fs.inotify.max_user_watches` setting. No fanotify (it needs `CAP_SYS_ADMIN`).

Hashing, thumbnails and publishing reuse the core as on Android: BLAKE3 by streaming the file; thumbnails 256 px on the long side, EXIF orientation applied, **JPEG** at falling quality until ≤ 20 KB (`image` decodes and encodes; its WebP encoder is lossless only, which can't reach that size, and every client decodes JPEG). Clients tell thumbnail formats apart by their magic bytes. HEIC/AVIF and videos get a thumbnail only when `ffmpegthumbnailer` or `ffmpeg` is installed; otherwise the entry has none. A sync runs 5 s after detection settles, at start, every 15 minutes while running, and on server events once M4 adds the WebSocket client.

### 12.3 Screens

Same flow as the Android app (§7, M3): setup (sign in, or redeem an invite; server field, pre-filled with the last one), pending approval (QR, code and fingerprint; polls every 3 s), home (zone cards, new zone, a "share N files to which zone?" chooser for handed-over files, and a status strip: key storage, each watched folder's state, tray, last sync or the server problem, Sync now, Pause / Resume), zone (file list and gallery, below; "Share new files from this computer", Add files…, Invite (copied to the clipboard), members with admit and expiry for owners, drop target), devices (approve after comparing code and fingerprint, revoke, each behind a confirmation), settings (watched folders with add/remove, start at login, notifications, account with fingerprint and data paths, sign out). Sign-out revokes this computer (M5; before that it only logged out), warns if it is the only device (§5.6), deletes the keyring item, wipes the database and restarts the app on the setup screen. Entries from other devices offer **Download** from M6b on. M5 adds zone admin for owners (rename, change roles, remove with a confirmation, "remove location data" for the zone), "Download new files automatically" per zone, and the GPS setting under Sending and receiving.

**Files and gallery** (both apps). Each file of a zone is a row: preview, name, kind, size, which device it is from, age, time left, and a button for what fits right now (Download; progress with Stop; Open, on the desktop also Show in folder; Try again). Device names come from the server, unverified, and are for display only. A click on the row opens the gallery over the whole window:

| | Desktop | Android |
|---|---|---|
| Turn | arrow keys, buttons, drag, touchpad swipe, wheel, preview strip | swipe |
| Zoom | double-click, `+` `−` `0`, Ctrl + wheel, touchpad pinch; drag moves | double-tap, pinch; drag moves |
| Close | Esc (leaves the zoom first), ✕ | back, swipe down, ✕ |
| Rest | `I` details, `D` download, Enter open | tap hides the buttons, details sheet, send to another app |

It shows the file itself once it is on the device (this device's own files right away), else the small preview, and says so. Nothing is downloaded just by looking. Pictures are decoded upright to at most 3072 px, for the open file and one neighbor on each side only; videos show a frame and play in the system's player. The gallery is dark in both themes. If the open entry expires or is withdrawn, the next one takes its place.

**Colors**: Settings has System (default), Light and Dark. On the desktop the choice is part of the settings in the database, so before sign-in the window follows the system; Android keeps it outside the account's data, so it survives signing out.

**Tray click on Linux**: the app answers `Activate` by opening the window, which is what a left click sends on KDE and most panels. GNOME's AppIndicator extension (Zorin's too) opens the menu on a single left click by design and sends `Activate` only for a double click; an app can't change that.

### 12.4 Transfers (M6b, after M4)

The iroh endpoint runs in-process. As a source the desktop serves the file at its stored path and checks its BLAKE3 hash first (a changed file fails with "file changed" instead of sending different bytes). As a receiver it saves to `Download/ShareZone/`, which detection excludes so received files are never re-published. The same request policies apply as on Android (§7.4; Wi-Fi-only and battery rules only apply on a laptop on battery). While the app runs it keeps the WebSocket open, so no push wake is needed; when it isn't running, requests fail fast as "offline" (§6.3). On suspend (logind `PrepareForSleep` over D-Bus) it closes connections; on resume it reconnects and runs a catch-up walk.

**As built (M6b, `engine/xfer.rs`):** the engine owns a `Transfers` with `PathOpener` and saves to `Download/ShareZone/` (in the profile's media root for test profiles). The event stream runs for the app's lifetime: on connect it serves still-open requests and syncs; request events are served; other zone events schedule a sync within a second. A request that needs a decision shows a notification with Send / Decline (it waits for the click on its own thread) and the same question in the window on every main screen. Conditions come from NetworkManager's `Metered` property and `/sys/class/power_supply` (discharging at 15 % or less). Each tile from another device shows Download, the progress with stop, "Asking the other device…", "Failed · try again" or "On this computer · open". The install script adds a Nautilus script and a Dolphin service menu, "Share with ShareZone", which run `sharezone --share`.

### 12.5 Work plan

**M6a: detection and listing** (no dependency on M4; can start any time):
1. Core: path update on known files, and a `fingerprint()` (16 hex digits of the device id) next to `link_code()`; tests. Android: show the fingerprint on the pending screen and in the approve dialog.
2. `engine/`: settings, folder resolution, identity and classification, walk and reconcile, inotify watcher with debounce, thumbnails, Secret Service key wrapper, sync loop. Integration tests on temp folders: create, `.part` rename, rename, move out, delete, unmounted folder, watch-limit fallback.
3. `ui/`: the screens of §12.3 with GPUI; tray; single instance; autostart; notifications for own pending devices.
4. Build and install scripts.
5. End to end on this PC with the phone on production: approve the desktop from the phone (QR), a screenshot on each side appears on the other, deletes propagate.

**M6a results (2026-12-13).** Steps 1–4 are done. Tests: crypto 16 (fingerprint included), core lib 5 (rename follows the path, `follow_known`, `live_files`), core end to end 3, desktop unit 7 (identity follows renames, filters and classification, baseline walk, renames, deletes, missing folder, JPEG thumbnail ≤ 20 KB, seed wrapping, single-instance handover), desktop watcher 2 (live: screenshot, `.part` then rename, rename, folder rename, folder delete, move out, delete; a vanished folder keeps its files), and an opt-in Secret Service test (`--ignored`) that creates and removes its own item. Step 5 ran against a **local server** instead of production (production accounts are the user's to create), with `devsim` as the phone and a tablet, the app running under Xwayland so it could be driven by XTest and captured with `xwd`: sign-in, approval by code, the screenshot published with its thumbnail and seen by the "phone", the phone's entries with thumbnails shown on the desktop, delete propagation, approving the tablet from the desktop (it then got the zone key), `--share` handover with the zone chooser, pause (detected but not published) and resume (only later files published), sign-out with restart. A short native Wayland run started cleanly.

Bugs found that way (and in review) and fixed: renaming a folder inside a watched folder would have withdrawn all its files (the files under the new name are now re-pointed before the delayed reconcile; covered by the watcher test); the second catch-up walk at start reached 5 minutes behind the baseline and published existing files; long text widened the content past the window; a `SHAREZONE_HOME` test profile wrote the user's real autostart entry; startup with a saved server but no database created a keyring item, and the restart after sign-out dropped `--no-keyring`.

Still open from M6a: the real end to end with the phone on production (needs the Android build with the fingerprint, 0.3.1, installed, and the user's own account); drag and drop and the portal file chooser are untested by automation; the inotify watch-limit fallback is implemented but untested (lowering the limit needs root); the tray was checked only by its D-Bus registration, not visually.

**M6b: transfers** (after M4): serve and receive through the core's transfer engine, request prompts as notifications, download button and progress, suspend/resume handling (logind `PrepareForSleep` instead of M6a's clock-jump check), and a "Share with ShareZone" context-menu entry for Nautilus and Dolphin (the launcher's "Share files…" action and file arguments already work since M6a).

**M6b results (2026-12-13).** `desktop/tests/transfer.rs` runs the real engine (own profile, fixed key, notifications off) against a local server, with a core-only "phone" and a second user: the desktop downloads a 2 MB photo into `Download/ShareZone/` and doesn't index it; a new desktop photo is published and served to the phone without a prompt; the other user's request waits as an ask until Send; a file edited in place after sharing is refused with "changed"; with auto-pull on (M5), a new photo from the phone arrives by itself. Not covered by automation: the notification buttons, the context-menu entries (checked by rendering the script), and suspend/resume (needs a real sleep).

### 12.6 Windows (M7)

The same program: same engine, window, features and version as on Linux, built for `x86_64-pc-windows-gnu`, for 64-bit Windows 10 and 11. Everything that talks to the system is in `desktop/src/platform/{linux,windows}.rs` and `desktop/src/ui/tray/{linux,windows}.rs`, with the same functions on both sides; nothing else has OS calls.

| Area | Windows |
|---|---|
| Drawing | GPUI's own Windows backend (Direct3D 11, DirectWrite); Segoe UI and Consolas |
| Single instance | Named pipe, its name derived from the profile's folder (so one per user); only that user can write to it. `--quit` asks the running app to exit (the installer uses it) |
| Start at login | `HKCU\…\CurrentVersion\Run` value "ShareZone", so it shows up in Task Manager's startup list |
| Tray | Notification area icon on its own thread (left click opens, right click menu as on Linux); added again when Explorer restarts. There always is a tray, so closing the window never quits |
| Device key | Wrapping key in **Credential Manager** (generic credential per server, on this computer only, never roaming) |
| Files | `%LOCALAPPDATA%\ShareZone\{data,config,logs}`: not the roaming folder, because the device key belongs to one computer |
| Watched folders | The known folders Pictures, Videos and Downloads, wherever they were moved (OneDrive too). `ReadDirectoryChangesW` through `notify` |
| File identity | Volume serial number + 128-bit file id + creation time, instead of device + inode + birth time |
| Skipped | Also files and folders with the hidden or system attribute (`desktop.ini`, `Thumbs.db`), and cloud placeholders ("available online"): reading one would download it. It counts once its content is local |
| Notifications | Toasts, Send / Decline included; the app registers its id (`dev.sharezone.ShareZone`) under `HKCU\Software\Classes\AppUserModelId` |
| Conditions | Metered: WinRT connection cost. Low battery: `GetSystemPowerStatus`. Suspend and resume: `PowerRegisterSuspendResumeNotification` |
| Thumbnails | HEIC and videos through the shell (what Explorer shows), else ffmpeg if it is in `PATH` |
| Explorer | "Send to → ShareZone" hands over a whole selection; "Share with ShareZone" in the context menu (Windows 11: under "Show more options") starts the program once per file, and the app joins launches less than 3 s apart into one share |
| Distribution | `ShareZone-Setup-<version>.exe` (NSIS): per user in `%LOCALAPPDATA%\Programs\ShareZone`, no administrator rights, `/S` for silent, uninstall in Settings → Apps (keeps the ShareZone data). **Not code-signed** (a certificate costs money), so SmartScreen warns at the first start |

What Windows does differently and would have broken silently:

- **A file being copied has its final size from the start**, so "size and time unchanged" doesn't mean finished. Before a file is indexed, the watcher opens it denying other writers; if one is still there, it waits.
- **A folder counts as modified whenever something in it changes.** Only created and renamed folders are scanned; a changed one is ignored.
- **An open database can't be deleted.** Signing out leaves a `wipe-pending` marker, the restarted app waits for the old process (`--after <pid>`) and deletes the state before opening anything; a marked state is never opened.
- **Names of received files**: device names (`CON`, `NUL.txt`, …) get an underscore, trailing dots and spaces are dropped. Received files are marked as coming from the internet (`Zone.Identifier`), as browsers do, so Windows warns before it runs a received program.

Bugs found on the way that also affected Linux, fixed for both: "Start at login" is on by default but was only registered at the second start (now at sign-in; sign-out removes it); a long invite or server address ran out of its text field (the field scrolls now); the sign-out question pushed its own buttons out of the window; and a file renamed (or on a disk that disappeared) between being detected and being hashed was dropped from the index for good. It now stays, and is hashed at its new path.

**Building** (`tools/build-windows.sh`, on Linux without root): MinGW and NSIS from the distro's packages, unpacked under `~/opt/win`. GPUI's release build needs its shaders precompiled with Microsoft's `fxc`; the script compiles them once per GPUI version with `tools/windows/shaderc.c` and Microsoft's `d3dcompiler_47.dll` in an isolated Wine (`tools/windows/wine.sh` hides the home folder: Wine links its Pictures and Downloads to the real ones). Wine's own compiler can't handle these shaders. On Windows with Visual Studio's build tools, a plain `cargo build --release -p sharezone-desktop` should work too (untested).

**Tested (2026-12-15), all under Wine 11 on Linux.** The Windows builds of the crypto, core, desktop unit, watcher, Credential Manager, sign-out and transfer tests. The window by hand: create an account, zone, detection and publishing of a photo with its thumbnail, tray menu, three `--share` launches joined into one, settings, start at login, sign-out with restart. The installer: silent install, upgrade while the app runs, uninstall while it runs. The shipped program itself was started in the tray, signed in, synced and quit. For the window, Wine needed a test build that picks fonts through an older DirectWrite call, and stand-ins for two system DLLs (`icuuc.dll`, `directmanipulation.dll`); the shipped program has none of that, which also means **the shipped window has not been seen yet**.

**To check on a real Windows PC:** the window (fonts, scaling, DirectComposition, window buttons), toasts with their buttons, shell thumbnails (HEIC, video), OneDrive placeholders, suspend and resume, metered connections, the Share entries in Explorer, the firewall question at the first direct connection, SmartScreen.

## 13. Updates from GitHub releases

Every variant checks the latest GitHub release and offers the update. Nothing installs silently, and nothing replaces a running server.

**Shared (`crates/sharezone-update`, no sync engine):** ask `api.github.com/repos/<repo>/releases/latest` for the tag and assets; compare versions with semver; download the asset and `SHA256SUMS`; refuse unless the asset's SHA256 is listed there; keep the previous file as `<name>.prev`. Checks are on start and on a button, never in a loop. Offline or rate-limited (60 requests/h without a token) just means "no check". Trust: the checksums come from the same release, so they prove the download matches the release, not that the release is genuine. Signing the checksums with a key kept off the build machines is the next step if that matters.

| Variant | Check | Install | Restart |
|---|---|---|---|
| CLI (Pi service) | `sharezone-cli update --check`; the TUI Overview shows it | replace `~/.local/bin/sharezone-cli` by rename, keeping `.prev` | `service restart` when the service is running |
| Linux desktop | a check at start (logged), `sharezone --update-check` | replace the binary under `~/.local` (as `install-desktop.sh`) | relaunch on the user's click |
| Android | once a day in the background (WorkManager); a notification when it is ready | download the APK, verify, open the system installer from the notification; the user confirms | the system restarts the app |
| Windows | as Linux desktop | run the new installer silently (`/S`) | relaunch |
| Server (Pi) | `deploy/check-update.sh` (copied there by `deploy.sh`) | manual: `docker compose pull && up -d` after a data-volume backup | the container restarts (a second) |

**Why the server stays manual:** it holds the real account's data, and its schema migrations run on start. Automatic updates there would make a bad release a production outage with no say.

**Requirements for every variant:** same signing key (Android), SHA256 of each asset listed in `SHA256SUMS`, the previous binary kept for rollback, and no update while a transfer is in progress.

## 14. Lists on the devices: a server that only passes data on

File contents never touch the server's disk. The lists of shared files did, encrypted: name, size, preview, with who shares when in the clear. With `SZ_LISTS=devices` the server doesn't store those either. It's the operator's choice for the whole server; the default stays `server`, because it needs no device that is always on (see "What it costs").

| | `SZ_LISTS=server` | `SZ_LISTS=devices` |
|---|---|---|
| Accounts, devices, zones, roster, sealed zone keys | stored | stored |
| Events about members, devices and keys | stored 30 days | stored 30 days (an owner's device that was offline must learn that it has to change a key) |
| File lists | stored, encrypted, until they expire | on the devices only |
| Requests, device addresses | stored | in memory |
| Events about files and requests | stored 30 days | passed on, not stored |

**Lists.** Each device keeps its own list per zone. A `ListItem` holds the same ciphertexts as an entry (§5.4), a growing sequence number, the times, and the device's Ed25519 signature over all of it and the zone. A removed file is an item without a body, kept until the entry would have expired. So lists can be passed on by any device: a third one can hold items back, but can't change, add or remove any. The receiver checks the signature, that the verified roster admits the source as a member, sizes, and the zone's expiry; a source with an invalid item is refused for that exchange.

**Swapping** (`core/src/swap.rs`): ALPN `sharezone/list/1` on the endpoint that transfers use, framed the same way. `Hello{v, zone, have}` → `Have{have}` or `Refuse{reason}`, where `have` says per source how far its list has arrived; then both sides send `Item*`, `End` and `Stored{refused}` at the same time. Only devices admitted by the verified roster get an answer other than "not in this zone", which is also the answer for unknown zones.

**Who calls whom.** A sync visits each device that is online (event stream open and address published) once after connecting, whenever this device's own list has news for it, and every 15 minutes. A device publishes its address before it looks who is online, so of two that connect at the same moment the later one sees the other. What a visit brings shows up in the apps as an `entry_added` event.

**Offline devices.** After a sync, a device names those that still lack its news (`PUT /zones/{id}/waiting`, in memory). When one of them can be reached, the server tells the waiting device: over its event stream, or by push `{"t":"list","id":<zone>}`, at most every 10 minutes. Devices that are never online together get each other's news through a third one that is.

**Requests** name the zone and the source, since the server can't look them up. The source sends a file only if its own list for that zone has it.

**Switching.** On a start with `devices` the server deletes the stored lists, requests, addresses and their events, and rewrites the database file so that nothing is left in it. Devices notice at their next sync and list their files again by themselves; switching back works the same way. Clients before this version can't publish or request there; publishing is refused with a request to update. **So update every device first.** Not covered by the wipe: backups of the volume, file system snapshots, and the `cache.db` that ntfy kept in its volume before it was switched to memory. Delete those by hand.

**What it costs**
- A device sees new files only once a device that knows of them is online at the same time. With only phones in a zone that can take long; an always-on device (desktop app, `sharezone-cli`) closes the gap. A new device starts empty until then.
- An always-on member device is an ordinary device: it holds the zone key and can read the list. On the same machine as the server, whoever controls that machine can read the lists there, which defeats the point against that person. Against a stolen server disk or backup, it depends on where the device's data is.
- The server still sees who is a member, which device is online and from where, and who asks whom for a file (an id, no name) while it passes that on. It just doesn't write it down.
- Only the sharing device can take a file off its list. The REST API for stored lists also lets a zone's owner do it; no app offered that.

**Tested (2026-12-25):** `core/tests/lists.rs` against a real server with real iroh endpoints over loopback: devices that never meet, removals while others are away, a device added later, downloads, a request naming the wrong zone, all connecting at once, server restarts, switching both ways, an outsider, and a member that forges items; repeated under load. `server/tests/flow.rs` searches the raw database files for leftovers after the switch. The real server and command-line programs by hand on one machine. **Not yet tried:** a phone, a relayed connection, and different networks.

## 15. Without accounts

A design for zones without accounts, where the server only keeps blind mailboxes, is in [ACCOUNTLESS.md](ACCOUNTLESS.md); the code is `crates/sharezone-accountless`. The server supports it next to accounts, and the desktop app has changed over. Android and the command-line version haven't yet.
