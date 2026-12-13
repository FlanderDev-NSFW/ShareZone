# ShareZone — Design

Status: **draft for review** · 2026-12-12 · M0 spikes passed ([SPIKES.md](SPIKES.md)) · M1 server core deployed (§6.1, §9) · M2 core crates done (§5, §10) · M3 Android detection and listing done (§7, §10) · M6 desktop planned (§12)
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
- Server-side storage of files. The relay streams bytes live and stores nothing.
- Play Store distribution. The APK is sideloaded.

---

## 2. Decisions

| Area | Decision |
|---|---|
| Name / repo | **ShareZone**, `D:\Repos\ShareZone`, Cargo workspace |
| Stack | Rust core + Rust server; Android = Kotlin/Compose shell via **UniFFI**; desktop = **GPUI**, Linux first (later) |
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
| MVP scope | Everything except the desktop app |

One earlier decision was dropped: the "24 h relay store". With iroh the relay only forwards encrypted QUIC packets live. Interrupted transfers resume with a byte offset (§6.4), so nothing is ever stored on the server.

---

## 3. Architecture

```
┌─────────────── Android phone ───────────────┐        ┌──────────── Raspberry Pi (Docker) ────────────┐
│ Kotlin shell (Compose UI, WorkManager,       │        │  sharezone-server (axum)                       │
│  MediaStore, FGS, NsdManager, UnifiedPush)   │ HTTPS  │   ├ REST API + WebSocket events                │
│        │ UniFFI                               │◄──────►│   ├ SQLite (rusqlite, WAL)                     │
│ sharezone-core (Rust)                        │  via   │   ├ ntfy publisher (Web Push, RFC 8291)        │
│   api client · crypto · roster · transfer    │ CF     │   └ iroh relay (/relay, WebSocket)             │
│   iroh endpoint                               │ tunnel │  ntfy (UnifiedPush distributor backend)        │
└───────────────┬──────────────────────────────┘        └───────────────────────▲───────────────────────┘
                │  iroh QUIC: LAN direct  /  hole-punched  /  via relay          │
┌───────────────▼──── Linux desktop (later) ────┐                                │
│ GPUI app · sharezone-core · inotify watcher    │────────────── HTTPS ───────────┘
└────────────────────────────────────────────────┘
```

**The server is trusted for availability, not for confidentiality or integrity.** It routes requests, stores encrypted blobs and wakes devices. It can deny service, but it can't read files or metadata, and it can't add a device to a zone without the zone's own devices noticing (§5).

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
├ tools/                     # build-android.sh (native libs, bindings, APK), server build helpers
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
2. It shows a QR code (public key plus a 6-digit confirmation code derived from the key).
3. An already-trusted device of the same user scans the QR code, or types the code, and confirms. It signs a **device certificate** `{user_id, device_pubkey, name, created_at}`.
4. The server stores the certificate. Every device verifies certificate chains back to the user's **first device**, which is trusted on first use and pinned by the other devices and by zone owners.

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
| Thumbnail (WebP, ~8–20 KB) | same scheme, own nonce, AAD label `"sharezone/v1/entry-thumb\0"` (so a thumbnail can't pass as metadata) | blob size |
| File bytes in transit | iroh QUIC (TLS 1.3 to the peer's NodeId); the relay only forwards ciphertext | nothing |
| Push payload | Web Push encryption to the device's UnifiedPush keys; contains only `request_id` | nothing (ntfy sees opaque bytes) |

The BLAKE3 hash in the metadata lets the receiver check that it got exactly the advertised file.

### 5.5 What clients verify (M2, `sharezone-core`)
- **Certificates:** each user's chain is verified back to their self-signed first device, which is pinned on first sight (TOFU). A different anchor later is an error. Every verified device is remembered, so a signer that is revoked afterwards still vouches for certificates it issued.
- **Roster:** the whole log is replayed with the server's own rules (chain position, `prev_hash`, signature, signer is a certified owner device, last-owner invariants). Op hashes are stored, and a later log must extend the stored prefix, so a server that rewrites history is caught. To verify ops signed by devices that were revoked since, clients fetch `GET /zones/{id}/signers` (all devices, any state, of every user who signed an op).
- **Entries:** shown only if the source device is certified and admitted by the verified roster and the blob decrypts under the zone key; anything else is cached with a `problem` and not shown as content. When a new key arrives, entries are re-fetched so earlier undecryptable ones resolve.
- Server member lists that disagree with the roster are surfaced as warnings (§8).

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
| Zones | `POST /zones {id, name, genesis}` · `GET /zones` · `GET/DELETE /zones/{id}` · `PATCH /zones/{id}/settings` · `GET /zones/{id}/roster?since=seq` · `POST /zones/{id}/roster` (signed op) · `GET /zones/{id}/devices` (active devices, with `has_current_key`) · `GET /zones/{id}/signers` (M2: every device of users who signed the roster, for certificate chains) · `PUT /zones/{id}/keys {epoch, envelopes}` (add for the current epoch, or rotate to current+1) · `GET /zones/{id}/keys/mine` |
| Entries | `POST /zones/{id}/entries` (batch ≤ 100, `meta_ct` ≤ 4 KB, `thumb_ct` ≤ 64 KB, must use the current epoch, idempotent by entry ID) · `GET /zones/{id}/entries?since=seq&limit=&thumbs=` (includes tombstones) · `DELETE /zones/{id}/entries/{entry_id}` (source user or owner) |
| Requests | `POST /requests {entry_id}` · `GET /requests?role=incoming\|outgoing&active=` · `GET /requests/{id}` · `POST /requests/{id}/ack` (source; returns the requester's address) · `POST /requests/{id}/decision {accept}` · `POST /requests/{id}/status {status, detail?}` |

Request statuses: `pending → acked → (needs_tap | accepted) → transferring → done`, plus the final states `denied`, `failed` (either side may cancel) and `offline` (no ack within `SZ_ACK_TIMEOUT_MS`, default 15 s).

### 6.2 WebSocket `/api/v1/events`
Used only while an app is visible or the persistent service is running. Connect with the bearer header and `?since=<last cursor>`. The first frame is `{"type":"hello","head":N,"resync":bool}` (`resync` means the cursor is older than the 30-day log: refetch over REST). Then come `{"type":"event","event":{cursor, kind, zone_id, payload, at}}` frames with kinds `entry_added`, `entry_deleted`, `roster_changed`, `zone_updated`, `keys_updated`, `request_incoming`, `request_updated` and `device_changed`. Zone events go to all members; request and device events go to the affected users. Device events carry `needs_key` (seal the zone key for this device) or `rotate` (rotate the epoch). The server pings every 30 s and closes the stream when the session is revoked.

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

### 6.4 Transfer details
- Single QUIC stream per file. The header carries `request_id`, `offset` and the expected size, then raw bytes follow.
- **Resume:** if the connection drops, R re-requests with `offset = bytes_received`, and S seeks and continues. The final BLAKE3 hash is checked over the whole file.
- **Auto-pull:** a device subscribed to a zone requests new entries itself, through the same flow and subject to its own Wi-Fi and battery policy.
- **GPS stripping option:** when enabled, S removes GPS data from JPEG files (and from HEIC and MP4 where feasible) on the fly. The metadata then advertises a "stripped" variant hash, computed before streaming.

---

## 7. Android app

### 7.1 Modules
Planned: `app` (Compose UI, navigation) · `core-ffi` (generated UniFFI Kotlin plus `.so` files per ABI, built with cargo-ndk; about 10.5 MB per ABI with iroh) · `detect` (workers) · `transfer` (TransferService, UIDT jobs) · `push` (UnifiedPush connector 3.x) · `discovery` (NsdManager into the core).

**As built in M3:** one Gradle module, `android/app` (package `dev.sharezone`), split by file rather than module until M4 makes the split pay off: `ShareZoneApp.kt` (core lifecycle, server choice), `KeystoreSeedWrapper.kt` (AES-GCM Keystore key wraps the device seed through the core's `SeedWrapper` callback), `Media.kt` (MediaStore scan, reconcile, hashing by file descriptor, WebP thumbnails ≤ 20 KB), `Work.kt` (workers), `AppViewModel.kt` / `Ui.kt` / `MainActivity.kt` (Compose UI), `ShareActivity.kt`. The UniFFI Kotlin and `libsharezone_ffi.so` are generated by `tools/build-android.sh` and not checked in. `compileSdk` is 37.1 (AndroidX now requires it), `targetSdk` 36, `minSdk` 29, arm64 only.

### 7.2 Background layer

| Component | Trigger | Mechanism | Job |
|---|---|---|---|
| `MediaIndexWorker` | MediaStore change | Unique one-time WorkManager job with `addContentUriTrigger(descendants)` on Images and Video (and Files when All files access is on); ~3 s update delay, ~45 s max; re-enqueued in `finally` | Check access (full or partial). Compare `getVersion`, then query `generation_modified > cursor` per volume and de-duplicate by `(volume, _ID)` (`DATE_ADDED` on API 29). Not `generation_added`: pending items, such as screenshots, are published later and would be missed (found in M0). Classify by `RELATIVE_PATH` / bucket, write to the local index, enqueue sync |
| `MetadataSyncWorker` | Index changed | WorkManager, any network, backoff | Make a thumbnail, encrypt metadata and thumbnail, batch-POST |
| `CatchUpWorker` | Every process start (M3) | Unique one-time WorkManager job, no constraints | Run the delta once. WorkManager re-creates its jobs when it thinks the app was force-stopped (also after updates), and a content trigger that had already fired is lost with them: on a Pixel the change that started the process was never indexed until this was added. The cursor makes it one query when idle |
| `SafetyNetWorker` | Every 3 h | Periodic WorkManager | Re-run the delta; **reconcile deletes** (indexed IDs missing from MediaStore lead to `DELETE /entries`); re-arm triggers |
| `ContentObserver` | App visible | Live observer | Instant UI updates; `NOTIFY_DELETE` speeds up delete propagation |
| `ShareZonePushService` | ntfy message | UnifiedPush `PushService` plus `RAISE_TO_FOREGROUND` | Decode `request_id`, start `TransferService` (try/catch) |
| `TransferService` | push / user / persistent mode | FGS `connectedDevice\|dataSync`; Wi-Fi lock and wakelock; `onTimeout` handled | Ack, authorize, apply policy, serve through iroh |
| `PresenceService` | user setting "persistent" | Long-lived `connectedDevice` FGS with a permanent notification and an open WebSocket | Replaces the push wake on devices whose maker kills ntfy |
| User download | tap | UIDT (API 34+) or WorkManager FGS worker (29–33) | Receive through iroh, save to `Download/ShareZone/` via MediaStore |
| Share-sheet target | `ACTION_SEND(_MULTIPLE)` | Activity | Pick a zone and publish an entry to that zone only. M3 copies the file to `files/shared/` (URI grants expire before a later request could be served) and skips it when this device already publishes the same bytes to that zone |
| Discovery | network change / visible / transfer | `NsdManager`, `NetworkCallback`; `MulticastLock` only on old releases | Feed LAN addresses into iroh |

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

### 7.4 Per-device settings
Request policy (auto in own zones · always ask · always auto) · Wi-Fi-only transfers · pause on low battery · presence mode (push / persistent) · All files access toggle · strip GPS (default off; zones can override) · auto-pull per zone.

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

Migrations are numbered SQL batches tracked in `PRAGMA user_version`. Tokens are stored only as SHA-256 hashes. A janitor runs every 10 minutes: it removes expired entries, challenges and old events, sessions and invites, and moves stuck requests to `offline` or `failed`.

`zone_members` is used for server-side API authorization; `roster_ops` is the cryptographic source of truth that clients verify. They have to agree, and clients warn if they don't.

---

## 9. Deployment (Pi)

- `deploy/compose.yaml` (project `sharezone`, files in `~/sharezone` on the Pi): `caddy` on 127.0.0.1:62549 routes `/api/*` to `server:8080` and everything else to `relay:3340` (iroh relay, `--dev` behind the tunnel). `ntfy` runs on 127.0.0.1:62550 with `auth-default-access: deny-all` and the declarative ACL `*:up*:rw`, so only UnifiedPush topics work and no ntfy accounts exist. Volumes `server-data` and `ntfy-data` live under Docker's data-root on the RAID. The server posts to ntfy over the Docker network (`SZ_PUSH_REWRITE=https://push.flander.dev=http://ntfy:80`), never through Cloudflare, which 403s script User-Agents.
- Build and deploy: `tools/build-server-pi.sh` (cargo-zigbuild, aarch64, glibc 2.36+) puts binaries in `deploy/bin/`, then `deploy/deploy.sh` copies the files and runs `docker compose up -d --build`. The image is `debian:trixie-slim` plus the prebuilt binary, running as a non-root user.
- Server config is environment-only: `SZ_BIND`, `SZ_DB`, `SZ_PUSH_REWRITE`, `SZ_ACK_TIMEOUT_MS`, `SZ_SETUP_INVITE_FILE`, `SZ_LOG`.
- Cloudflare public hostnames (already configured): `sharezone.flander.dev → http://127.0.0.1:62549` (API, events, `/relay`) and `push.flander.dev → http://127.0.0.1:62550`. Use `127.0.0.1`, not `localhost`, because of the IPv6 lesson from Nextcloud.
- Respect Cloudflare's limits: small JSON or blob bodies (well under 100 MB), WebSocket heartbeats, and reconnect handling. The relay carries live QUIC-over-WebSocket. Cloudflare's terms on bulk relay traffic are accepted as a risk for now (§2) and should be revisited if relay volume grows.
- Later: a UDP port forward for STUN or the iroh address-discovery service on the Pi to improve hole-punching.

---

## 10. Milestones

| # | Milestone | Done when |
|---|---|---|
| **M0** ✅ | **Spikes** (de-risk). Done 2026-12-12, all passed: [SPIKES.md](SPIKES.md) | (a) iroh relay on the Pi reachable through the Cloudflare tunnel; two devices on different networks connect through it. (b) A UniFFI and Gobley "hello" in an Android app calling async Rust. (c) Device test: All files access shows non-media `Download/` files in `MediaStore.Files`. (d) ntfy plus connector 3.x wakes a sleeping test app and starts a foreground service (with and without the battery exemption) |
| **M1** ✅ | **Server core**. Done 2026-12-12: 3 integration tests plus a smoke test on the Pi through the real ntfy | Invites, accounts, sessions, devices, zones, roles, entries and requests API; WebSocket events; SQLite migrations; docker compose deployed on the Pi |
| **M2** ✅ | **Core crate**. Done 2026-12-13: 16 crypto tests, 4 store tests and 2 end-to-end tests against a real server, all passing on the host and on the phone (arm64 Android) | Crypto (device keys, certificates, roster log, zone keys, metadata AEAD); API client; local index; tests |
| **M3** ✅ | **Android detection and listing**. Done 2026-12-13: tested on a Pixel 10 Pro against a local server with a simulated second device (`examples/devsim.rs`): sign-in and approval by code, background detection (also after the process was killed), publish both ways with thumbnails, delete propagation, share target, auto-share toggle, admitting a second user | Workers, metadata sync, thumbnails, zone listing UI, share-sheet target, delete propagation, expiry |
| M4 | Transfers | iroh endpoint in the core; TransferService; push wake; ack and offline timeout; policies (own-zone auto, ask, Wi-Fi-only, low battery); resume; downloads saved via MediaStore |
| M5 | Polish | Onboarding and health screen, OEM guidance, presence-mode switch, auto-pull, All files access toggle, GPS stripping, zone admin screens, invite sharing |
| M6a | Desktop detection and listing (§12; independent of M4) | GPUI app with tray and autostart, inotify on the XDG Pictures/Videos/Download folders, Secret Service key storage, listing and publishing, approval by code + fingerprint |
| M6b | Desktop transfers (§12.4; after M4) | Serve and receive through iroh, request notifications, downloads to `Download/ShareZone/`, suspend/resume |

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
| The 6-digit link code has ~20 bits, so a malicious server could grind a device key that matches it | Done in M3: the Devices screen scans the QR code (full device id); the typed code only confirms a device the user can see |
| The zone's auto-join flag is a server setting, so a client can't tell whether a new device of a member needed an `AddDevice` | Clients admit certified devices of members unless the roster removed them; consider moving the flag into the roster |
| An old-epoch envelope whose sender was since revoked can't be authorized by a device that never saw it | Rare: rotation on revocation re-seals the current key; entries from that epoch show "no key" |
| Device key seed is stored in the core's SQLite file | Done in M3 on Android: wrapped with a Keystore AES-GCM key (plain seeds are migrated). Desktop: Secret Service in M6 (§12.1), plain only as a flagged fallback |
| TLS to the server uses rustls with ring, which has no post-quantum key exchange (rustls deprecates it for that reason) | Contents are E2E encrypted anyway; iroh uses ring too. Revisit with PQ TLS later |
| No WebSocket event client in the core yet | Moved to M4 (requests need it). M3 listing syncs on app open, on "Sync", and after detection; pending approval polls every 3 s |
| Copies made by the share target in `files/shared/` are never removed | Prune them when their entries expire or are deleted (M4, with serving) |
| GPUI releases break their API (0.3.0 was the first standalone release, 2026-12-09) | Pin it exactly; the desktop engine has no GPUI dependency, so the UI layer could be replaced |
| Plain GNOME has no tray host | The desktop app keeps running without an icon; the launcher reopens the window (§12.1) |
| An unmounted watched folder could look like mass deletion | Missing folders are never reconciled (§12.2) |
| A device approved after a zone exists got its key only at the approver's next sync, so it couldn't publish (found on the phone in M3) | Fixed: approving a device hands over the keys of every zone right away (best effort; any later sync retries) |

---

## 12. Desktop app (Linux, M6)

Planned 2026-12-13. Same core, same server, same zones as Android; only detection, key storage, background model and UI differ. Not part of the MVP (§2). It is split so the half without transfers can start before M4.

### 12.1 Decisions

| Area | Decision |
|---|---|
| Platforms | Linux x86_64 (aarch64 builds for free), Wayland and X11, GNOME and KDE as the tested desktops. No Windows or macOS in M6 |
| UI toolkit | **GPUI from crates.io, pinned exactly** (`=0.3.x`; 0.3.0 was the first release from the standalone `zed-industries/gpui` repo, 2026-12-09, and releases carry breaking changes). Plain GPUI plus a few own widgets; the text input is adapted from GPUI's input example. No `gpui-component` until it has a release for the pinned GPUI |
| Crate | `desktop/` = crate `sharezone-desktop` in the workspace. `engine/` (watching, scanning, thumbnails, key storage, sync loop) has **no GPUI dependency** and is tested on its own; `ui/` and `tray.rs` sit on top. Uses `sharezone-core` directly, no FFI |
| Process model | **One process**: window, tray icon and background engine on one tokio runtime. Closing the window keeps it running; Quit is in the tray menu. Single instance through a socket in `$XDG_RUNTIME_DIR`: a second launch shows the running window (or hands over files to share) and exits |
| Start at login | **XDG autostart** entry (`~/.config/autostart/sharezone.desktop`, `--background`), on by default after setup, toggle in settings. Not a systemd user service: the tray and keyring need the graphical session anyway |
| Tray | StatusNotifierItem via `ksni` 0.3 (states: OK, syncing, needs attention, paused; menu: Open, Pause sharing for 1 h / until resumed, Quit). Plain GNOME has no tray host without the AppIndicator extension (Ubuntu ships it): then the app runs without an icon and the launcher reopens the window |
| Device key | The core's `KeyWrapper` (§5) implemented with a random AES-256-GCM key kept in the **Secret Service** (`oo7`, which also speaks the secret portal). A locked keyring at autostart waits for unlock; no Secret Service at all falls back to the plain seed with a warning on the health strip |
| Files and settings | State `$XDG_DATA_HOME/sharezone/state.db`; settings (watched folders, autostart, download folder, notifications) in the core's kv table; log `$XDG_STATE_HOME/sharezone/sharezone.log`, rotated, **never file names** (counts and error kinds only, as on Android) |
| Watched folders | Default: the XDG **Pictures, Videos and Download** folders, read from `user-dirs.dirs` so localized names (`Bilder`, `Downloads`, …) work. Users add or remove folders. `Download/ShareZone/` (where M6b saves received files) is always excluded |
| Sharing by hand | Drag files onto a zone, or "Add files…" (portal file chooser). Shared **by path, not copied** (disks are big, and a moved or deleted file just withdraws the entry). `sharezone --share FILE… [--zone NAME]` does the same from scripts and file-manager actions |
| Approving devices | A desktop has no camera, so it approves by comparing the 6-digit code **and a 16-hex-digit fingerprint** (64 bits of the device id) that both screens show, which closes the link-code grinding gap (§11) for this path. New desktops themselves show a QR code for the phone to scan, as on Android |
| Notifications | `org.freedesktop.Notifications`: own new device waiting for approval (M6a); incoming requests with Accept/Deny actions (M6b). Off switch in settings |
| Distribution | `tools/build-desktop.sh` plus `tools/install-desktop.sh` (user-local: `~/.local/bin`, `.desktop` file, icon, autostart). No Flatpak or AppImage in M6; Flatpak later (needs folder permissions, SNI and the secret portal) |

### 12.2 Detection

The desktop has no MediaStore, so the core's `(volume, media_id)` identity is filled in from the filesystem:

- `volume` = `fs:` + a random id per watched folder (kept in kv); `uri` = the absolute path.
- `media_id` = the first 8 bytes of BLAKE3 over `(st_dev, st_ino, birth time)`. It survives renames and moves within a filesystem and doesn't collide when an inode number is reused. Without a birth time (some filesystems), `(st_dev, st_ino)` alone.
- `added_at` = birth time (`statx`), else the first time it was seen. The publish rule is unchanged: only files added after a zone was joined or re-enabled are published (§7.2).
- A rename keeps the entry and its published name (renames are ignored, §2), but the stored path must follow it. **Core change:** `record_detected` updates `uri` when a known file turns up at a new path.

Live detection uses inotify (`notify` crate) on every directory under the watched folders:

| Event | Action |
|---|---|
| `IN_CLOSE_WRITE`, `IN_MOVED_TO` | Candidate; processed once nothing happened to it for 2 s and its size and mtime are unchanged a second later |
| `IN_CREATE` on a directory | Watch it, and scan it (files can land before the watch exists) |
| `IN_DELETE`, `IN_MOVED_FROM` without a matching `IN_MOVED_TO` | `mark_deleted`, which withdraws published entries |
| `IN_Q_OVERFLOW` | Full catch-up walk |

Skipped: hidden files and folders, symlinks, empty files, and in-progress names (`.part`, `.crdownload`, `.download`, `.tmp`, `~`, editor swap files). Browsers rename a finished download to its real name, which arrives as `IN_MOVED_TO`. In Pictures and Videos only image and video files count; in Download every file does.

Classification by path, then type: a `Screenshots` folder (also its localized names, e.g. `Bildschirmfotos`) gives `screenshot`; `Screencasts` gives `screen_recording`; anything under the Download folder gives `download`; otherwise `photo` or `video` by MIME type (from the extension).

**Catch-up walk** (at start, after resume from suspend, after an inotify overflow, and every 3 h): walk the folders with `stat` only, record files added since the last walk minus 5 minutes, and update paths of known files (renames while not running). Then **reconcile**: `stat` every indexed live file at its stored path; missing ones are deleted. The walk runs first, so a file renamed while the app was closed is found again before reconcile could drop it. The first run only sets the baseline, like Android: existing files are never published.

Safety rules:
- A watched folder that is **missing or unmounted** is skipped, and its files are **not** reconciled, so an unplugged disk never withdraws a whole zone.
- If inotify runs out of watches (`ENOSPC`), that folder falls back to a walk every 5 minutes, and the health strip explains the `fs.inotify.max_user_watches` setting. No fanotify (it needs `CAP_SYS_ADMIN`).

Hashing, thumbnails and publishing reuse the core as on Android: BLAKE3 by streaming the file; thumbnails 256 px on the long side, EXIF orientation applied, WebP at falling quality until ≤ 20 KB (`image` to decode, libwebp to encode). HEIC/AVIF and videos get a thumbnail only when `ffmpegthumbnailer` or `ffmpeg` is installed; otherwise the entry has none. A sync runs 5 s after detection settles, at start, every 15 minutes while running, and on server events once M4 adds the WebSocket client.

### 12.3 Screens

Same flow as the Android app (§7, M3): setup (sign in, or redeem an invite; server field), pending approval (QR, code and fingerprint), home (zones and a health strip: key storage, watched folders, tray, server reachable), zone (thumbnail grid, "Share new files from this computer", invite, members, expiry, drop target), devices (approve with code and fingerprint, revoke), settings (watched folders, start at login, download folder, notifications, sign out). Entries from other devices offer **Download** from M6b on.

### 12.4 Transfers (M6b, after M4)

The iroh endpoint runs in-process. As a source the desktop serves the file at its stored path and checks its BLAKE3 hash first (a changed file fails with "file changed" instead of sending different bytes). As a receiver it saves to `Download/ShareZone/`, which detection excludes so received files are never re-published. The same request policies apply as on Android (§7.4; Wi-Fi-only and battery rules only apply on a laptop on battery). While the app runs it keeps the WebSocket open, so no push wake is needed; when it isn't running, requests fail fast as "offline" (§6.3). On suspend (logind `PrepareForSleep` over D-Bus) it closes connections; on resume it reconnects and runs a catch-up walk.

### 12.5 Work plan

**M6a: detection and listing** (no dependency on M4; can start any time):
1. Core: path update on known files, and a `fingerprint()` (16 hex digits of the device id) next to `link_code()`; tests. Android: show the fingerprint on the pending screen and in the approve dialog.
2. `engine/`: settings, folder resolution, identity and classification, walk and reconcile, inotify watcher with debounce, thumbnails, Secret Service key wrapper, sync loop. Integration tests on temp folders: create, `.part` rename, rename, move out, delete, unmounted folder, watch-limit fallback.
3. `ui/`: the screens of §12.3 with GPUI; tray; single instance; autostart; notifications for own pending devices.
4. Build and install scripts.
5. End to end on this PC with the phone on production: approve the desktop from the phone (QR), a screenshot on each side appears on the other, deletes propagate.

**M6b: transfers** (after M4): serve and receive through the core's transfer engine, request prompts as notifications, download button and progress, suspend/resume handling, `--share` integration for Dolphin and Nautilus.
