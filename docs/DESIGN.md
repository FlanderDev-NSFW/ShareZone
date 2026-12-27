# ShareZone — Design

Status 2026-12-25: all apps and the server work without accounts. **How zones, devices, keys and the server work is in [ACCOUNTLESS.md](ACCOUNTLESS.md).** This document has the rest: goals, the apps, deployment, releases. Until 0.6 there were accounts; milestones and "as built" notes from that time still mention them, the sections about them are gone (see this file at the tag `v0.6.1`).
The research and the experiments it started from were removed after 0.8.0; they are in the history: [research](https://github.com/FlanderDev-NSFW/ShareZone/blob/v0.8.0/reports/Android%20reactive%20file%20detection.md), [results of the experiments](https://github.com/FlanderDev-NSFW/ShareZone/blob/v0.8.0/docs/SPIKES.md).

ShareZone moves files between your devices without you having to organise anything. Each device quietly notices the files you've just created. Every device in the same **zone** sees a list of them, and any of those devices can request a file. The file then goes straight from one device to the other, through a relay on the Pi only when a direct connection fails, and it is always end-to-end encrypted.

---

## 1. Goals and non-goals

**Goals**
- No-effort sharing of *recent* files (photos, videos, screenshots, screen recordings, downloads) among devices.
- Event-driven and battery-friendly on Android: no polling loops and no always-on socket by default.
- Peer-to-peer first. The self-hosted server coordinates and acts as relay of last resort.
- End-to-end encryption: the server (and Cloudflare) can't read file contents, names or thumbnails.
- No accounts: the server doesn't know who uses it, or with whom.
- Several people in a zone, with a role each.
- One Rust core shared by Android, desktop and server.

**Non-goals (for now)**
- A browser client. iroh is native-only (see §3.2).
- Full folder sync or backup. Only recent files appear, and entries expire.
- Server-side storage of files. The relay streams bytes live and stores nothing. The file *lists* are on the devices; the server keeps sealed messages about them in memory for those that are away.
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
| Offline source | **Fail fast**: no answer soon after a push wake means offline |
| Wake-up | **UnifiedPush via ntfy self-hosted on the Pi** (default); presence mode is **user-selectable** (push-wake or persistent service) |
| Encryption | E2E: per-device keys, zone keys sealed to each device, encrypted metadata and thumbnails |
| Device trust | A new device or person is **let in by someone in the zone**, who compares a number with them |
| Accounts | **None.** A device has another key in every zone; a person has a name and twelve recovery words |
| Roles | Per zone: Owner, Member, Viewer |
| Administration | **In the apps**, per zone; the server has nothing to administer but an optional access code |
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
┌─────────── Android phone ───────────┐          ┌──────── Raspberry Pi (Docker) ────────┐
│ Kotlin shell (Compose, WorkManager, │  HTTPS   │ Caddy ┬ sharezone-server (axum):      │
│  MediaStore, FGS, UnifiedPush)      │  via CF  │       │  blind mailboxes, in memory   │
│        │ UniFFI                     │◄────────►│       └ iroh relay (/relay)           │
│ sharezone-accountless: zones,       │  tunnel  │ ntfy (UnifiedPush, wakes phones)      │
│  mailboxes, transfers               │          └──────────────────▲────────────────────┘
└────────────┬────────────────────────┘                             │
             │ iroh QUIC: LAN direct / hole-punched / via relay     │
┌────────────▼────────────────────────┐                             │
│ Desktop (GPUI) or sharezone-cli,    │◄────────────────────────────┘
│ on the same library                 │
└─────────────────────────────────────┘
```

**The server is trusted for availability only.** It passes sealed messages on. It can lose or hold them back, but it can't read them, and it doesn't know which of them belong to whom ([ACCOUNTLESS.md](ACCOUNTLESS.md) §8 says what it can see).

### 3.1 Repository layout

```
ShareZone/
├ Cargo.toml                 # workspace
├ crates/
│ ├ sharezone-accountless/   # zones: log, keys, mailboxes, joining, transfers; `hub.rs` is what the apps use
│ ├ sharezone-core/          # index of this device's files, moving files over iroh, GPS removal, TLS
│ ├ sharezone-crypto/        # device keys, sealed boxes, hashing
│ ├ sharezone-proto/         # shared types, and what devices and server agree on
│ ├ sharezone-server/        # the mailboxes
│ ├ sharezone-ffi/           # UniFFI bindings for Android
│ ├ sharezone-cli/           # commands, terminal UI and service for machines without a screen
│ └ sharezone-update/        # updates from GitHub releases (§13)
├ android/                   # Gradle project (Kotlin, Compose), consumes sharezone-ffi via cargo-ndk + uniffi-bindgen
├ tools/                     # build-android.sh (native libs, bindings, APK), test-android.sh, build/install-desktop.sh, server build helpers
├ desktop/                   # GPUI app, crate sharezone-desktop (M6, §12)
├ deploy/                    # docker compose for the Pi (server + ntfy)
└ docs/                      # this doc, ACCOUNTLESS.md
```

### 3.2 Why iroh

iroh 1.x gives us, in a single library, LAN direct connections, QUIC hole-punching, relay fallback, and connections authenticated by the device's Ed25519 key. That's the whole transport ladder plus E2E in transit. The cost is native-only clients and a fast release cadence; pin the version and track security releases. **Verified in M0:** the iroh relay works behind the Cloudflare tunnel. Peers hole-punch direct within <0.4 s, even phone-on-mobile ↔ home over IPv6. Relay-only runs at about 1 MiB/s, limited by the home upload link. On Android the core must call `ndk_context::initialize_android_context` once through a small JNI function, which iroh's network monitoring needs.

### 3.3 Server components
- **sharezone-server** (axum): mailboxes under `/api/v2`, a WebSocket that tells of news in them, `/health`. All in memory: at most 8 MiB per mailbox, 512 MiB altogether (`SZ_MEMORY_MB`), 30 days. After a restart the devices put back what is missing. With `SZ_ACCESS_CODE`, only under `/<code>/api/v2`. Limits per network address: ACCOUNTLESS.md §3.
- **iroh relay** as a sidecar container; Caddy routes `/api/*` and `/<code>/api/*` to the server and everything else (`/relay`, `/ping`, `/generate_204`) to the relay, so both share one hostname. For `/relay` it first asks the server whether the access code is right (`/relay-allowed`).
- **ntfy** for waking phones. Devices post to it themselves (Web Push, RFC 8291, aes128gcm; no VAPID, which ntfy's UnifiedPush topics don't require); the server has no part in it.

---

## 4. Identity and roles

See [ACCOUNTLESS.md](ACCOUNTLESS.md).

## 5. Cryptography and trust

See [ACCOUNTLESS.md](ACCOUNTLESS.md).

---

## 6. Protocol

Mailboxes, joining and who may get a file: [ACCOUNTLESS.md](ACCOUNTLESS.md).

### 6.4 Transfer details
- Single QUIC stream per file: the request with an offset, then raw bytes.
- **Files on disk:** partial files live in `<download dir>/.sharezone-partial/<entry>.part`; a hash mismatch deletes the partial so the retry starts over. The final name is sanitised and made unique (`name (2).ext`), and the index remembers where each file was saved (`downloads` table, pruned after 30 days) so the listing can say "on this device". The source reads through an opener (Android: a content URI opened as a file descriptor; elsewhere a path); Android then moves the received file into `Download/ShareZone/` through MediaStore.
- **Addresses:** each device tells the zone its iroh addresses with its presence. Relay: the server's origin (Caddy routes `/relay`). No address lookup service and no `NsdManager`: on a LAN, iroh's own direct addresses already connect.
- **Resume:** if the connection drops, R re-requests with `offset = bytes_received`, and S seeks and continues. The final BLAKE3 hash is checked over the whole file.
- **Auto-pull:** a device subscribed to a zone requests new entries itself, through the same flow and subject to its own Wi-Fi and battery policy. **As built (M5):** a per-zone switch (`zone_prefs.auto_pull`) that only takes entries created after it was switched on, from other devices, not yet downloaded; each download attempt is counted (`pull_attempts`), so a failing entry is retried at most 3 times, 10 minutes apart. It runs after every sync: on the desktop while the app runs, on Android after each sync while the app is open, and from stay-connected mode where Android lets it start the transfer service from the background (when it refuses, the attempt waits for the next chance; not yet checked on a device).
- **GPS stripping option:** when enabled, S removes GPS data from JPEG files on the fly. The metadata then advertises a "stripped" variant hash, computed before streaming. **As built (M5):** JPEG only (HEIC and MP4 are sent as they are). The EXIF GPS IFD in the first 256 KiB is zeroed in place (values, entries and the pointer), so the size doesn't change and the rest of the file streams untouched (`gps.rs`). The decision is made when a file is hashed: the device setting, or any zone this device publishes to whose owner turned on "remove location data" (a device that publishes to several zones then strips for all of them). The local file remembers `gps_stripped`, and serving re-checks the stripped hash before sending.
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

## 9. Deployment (Pi)

- Settings are in `.env` (see `deploy/.env.example`), and nothing else has to be changed. `compose.https.yaml` on top makes Caddy take ports 80 and 443 with certificates of its own; the Pi doesn't need it. The images have fixed versions: raise the relay's together with `iroh`.
- `deploy/compose.yaml` (project `sharezone`, files in `~/sharezone` on the Pi): `caddy` on 127.0.0.1:62549 routes to `server:8080` and `relay:3340` (iroh relay, `--dev` behind the tunnel). `ntfy` (only with `COMPOSE_PROFILES=push`) runs on 127.0.0.1:62550 with `auth-default-access: deny-all` and the declarative ACL `*:up*:rw`, so only UnifiedPush topics work and no ntfy accounts exist. The server has no volume. `server-data`, which it had until 0.6, is neither used nor deleted.
- The server is the published image `ghcr.io/flanderdev-nsfw/sharezone-server` (arm64 and amd64): `debian:trixie-slim` plus the prebuilt binary, running as a non-root user. `.env` next to `compose.yaml` holds the version (`SZ_VERSION`).
- Deploy: `SZ_DEPLOY_HOST=<host> deploy/deploy.sh` pulls the image of the current version there, copies the setup, writes `.env` and runs `docker compose up -d`. For an unreleased server: `tools/build-server.sh arm64`, then `deploy.sh --local` builds an image tagged `local` over there.
- Server config is environment-only: `SZ_BIND`, `SZ_LOG`, `SZ_ACCESS_CODE`, `SZ_MEMORY_MB`, `SZ_IP_MB`, `SZ_CLIENT_IP` (the header in which the proxy names the caller; set in `compose.yaml`). What goes into `.env` over there is kept by `deploy.sh`.
- Cloudflare public hostnames (already configured): `sharezone.flander.dev → http://127.0.0.1:62549` (server and `/relay`) and `push.flander.dev → http://127.0.0.1:62550`. Use `127.0.0.1`, not `localhost`, because of the IPv6 lesson from Nextcloud.
- Respect Cloudflare's limits: small JSON or blob bodies (well under 100 MB), WebSocket heartbeats, and reconnect handling. The relay carries live QUIC-over-WebSocket. Cloudflare's terms on bulk relay traffic are accepted as a risk for now (§2) and should be revisited if relay volume grows.
- Later: a UDP port forward for STUN or the iroh address-discovery service on the Pi to improve hole-punching.

**Build environment** (Linux x86_64, no root needed). Rust stable via rustup. A per-machine `~/.sharezone-env`, not in the repo, which every build script sources, sets up the rest:
- Android (`tools/build-android.sh [--release] [--install]`): JDK 21, Gradle 9.x, Android SDK (platform 37.1 to compile, 36 as target; build-tools 36) with NDK 30, and `cargo-ndk`; it exports `JAVA_HOME`, `ANDROID_HOME`, `ANDROID_NDK_HOME` and `PATH`. Release builds are signed with a keystore whose path and passwords live in a properties file outside the repo (`-Psz.signing` overrides it).
- Tests of the Android app on this computer, without a phone (`tools/test-android.sh`): its screens, drawn for real, and the whole app on the real core with a server.
- Server (`tools/build-server.sh <arm64|amd64|all>`, which sources `tools/build-env.sh`): `cargo-zigbuild` with a Zig release unpacked in `~/opt/zig`.
- Desktop (`tools/build-desktop.sh`, `tools/install-desktop.sh`): GPUI needs the X11/Wayland, xkbcommon and fontconfig libraries. Without the `-dev` packages it still builds with `RUST_FONTCONFIG_DLOPEN=on` (fontconfig loaded at runtime) and `LIBRARY_PATH` pointing at a folder with a `libxkbcommon-x11.so` link to the runtime library.
- Debug builds install as `dev.sharezone.debug` ("-debug" version suffix) next to the release app. The build script deletes the extra `libiroh*.so` files cargo-ndk copies, keeping only `libsharezone_ffi.so`, and fails when Gradle fails.
- Tests against a throwaway local server: `SZ_BIND=127.0.0.1:8080 sharezone-server`, and zones made with `http://127.0.0.1:8080`. `SHAREZONE_HOME` (desktop) and `SHAREZONE_CLI_HOME` keep further devices apart on one computer. Never against production.

### 9.1 Pipeline and releases

GitHub Actions, only with GitHub's own actions, each pinned to a commit; downloaded tools are pinned by version or checksum.

- **`ci.yml`**: all tests for every push to `main` and every pull request: on Linux, the Android app's on the JVM, and those of the libraries and the desktop app on real Windows. It also builds the Android and Windows apps the way a release does.
- **`audit.yml`**: published security warnings about the libraries (`cargo audit`), every Monday and whenever `Cargo.lock` changes. Apart from the tests, so that a new warning never holds up a release.
- **`release.yml`**: a tag `v<version>` runs the tests, builds everything with the same scripts as above and publishes a GitHub release with `SHA256SUMS`, or nothing at all if one part fails: server (the image, tagged `<v>` and `latest`, and `sharezone-server-<v>.tar.gz` with the Docker setup), Android (`ShareZone-<v>.apk`), desktop (`ShareZone-<v>-linux-x86_64.tar.gz`, `ShareZone-Setup-<v>.exe`), and `THIRD-PARTY-NOTICES.txt` (`tools/third-party.py`). Started by hand it only builds. Each image is started and checked on a machine of its own processor type (`tools/test-server-image.sh`) and published right before the release; the tags `<v>-arm64` and `<v>-amd64` are its two halves.
- **Making a release:** raise the version in `Cargo.toml` and `android/app/build.gradle.kts` (with `versionCode`), add its section to `CHANGELOG.md` (`tools/version.sh v<version>` checks all three), push, then push the tag `v<version>`. If a download fails on GitHub's side, "Re-run failed jobs" continues with what is already built. Deploy from the published files: `deploy.sh` in the server archive, `tools/install-desktop.sh` in the Linux archive, `adb install -r` for the APK.
- **Signing key:** repository secrets `ANDROID_KEYSTORE_BASE64` and `ANDROID_SIGNING_PROPERTIES`. The APK is built unsigned; a separate job signs it with nothing but the Android SDK's tools (`tools/sign-android.sh`), so no dependency of the build ever runs next to the key. The script refuses any certificate but the one phones already know. The Windows installer isn't signed (§12.6).
- **No automatic deploy:** the pipeline has no access to the Pi. Rolling out stays a step for a person: unpack the server archive and run `SZ_DEPLOY_HOST=<host> ./deploy.sh`; unpack the Linux archive and run `tools/install-desktop.sh`; install the APK over the old one.

---

## 10. Milestones

| # | Milestone | Done when |
|---|---|---|
| **M0** ✅ | **Spikes** (de-risk). Done 2026-12-12, all passed: [results](https://github.com/FlanderDev-NSFW/ShareZone/blob/v0.8.0/docs/SPIKES.md) | (a) iroh relay on the Pi reachable through the Cloudflare tunnel; two devices on different networks connect through it. (b) A UniFFI and Gobley "hello" in an Android app calling async Rust. (c) Device test: All files access shows non-media `Download/` files in `MediaStore.Files`. (d) ntfy plus connector 3.x wakes a sleeping test app and starts a foreground service (with and without the battery exemption) |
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
| TLS to the server uses rustls with ring, which has no post-quantum key exchange (rustls deprecates it for that reason) | Messages are sealed anyway; iroh uses ring too. Revisit with PQ TLS later |
| Anyone who knows a server's address can use it for their zones | Optional access code; limits on memory per mailbox and altogether. The relay stays open to everyone |
| Losing all devices and the recovery words | Nobody can help; someone in the zone can invite the person anew. The apps ask to write the words down |
| GPUI releases break their API (0.3.0 was the first standalone release, 2026-12-09) | Pin it exactly; the desktop engine has no GPUI dependency, so the UI layer could be replaced |
| Plain GNOME has no tray host | Without one, closing the window quits and autostart shows the window (§12.1) |
| An unmounted watched folder could look like mass deletion | Missing folders are never reconciled (§12.2) |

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
| Server (Pi) | `deploy/check-update.sh` (copied there by `deploy.sh`) | manual: `deploy.sh`, or `docker compose pull && up -d` | the container restarts (a second) |

**Why the server stays manual:** everyone's devices depend on it, so a bad release would be an outage with no say.

**Requirements for every variant:** same signing key (Android), SHA256 of each asset listed in `SHA256SUMS`, the previous binary kept for rollback, and no update while a transfer is in progress.

## 14. Lists on the devices

A server that didn't store lists (`SZ_LISTS=devices`) was built with accounts and never released. Without accounts it's always so.

## 15. Without accounts

[ACCOUNTLESS.md](ACCOUNTLESS.md) has the design and what was tested; the code is `crates/sharezone-accountless`.

**`sharezone-cli`: one program has the zones.** `zones.db` can only be open once, but commands and the terminal UI are used while the service runs. So whoever holds the lock file opens the zones and listens on a socket in the data folder: the service, an open terminal UI, or a command for as long as it takes. The others send their requests there, one per connection, as a line of JSON. Folder and socket are for the same user only. The first line names the version; if it differs, the command says to restart the service instead of guessing. A service that isn't set up yet keeps running and waits.
