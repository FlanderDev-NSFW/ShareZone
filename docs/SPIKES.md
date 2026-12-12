# M0 spike results — 2026-12-12

All four spikes **passed**. Test hardware:
- **Phone:** Pixel 10 Pro, GrapheneOS, Android 17 (API 37). The spike app targets API 36.
- **Server:** Raspberry Pi 4 (Debian 13) behind the Cloudflare tunnel.
- **Build host:** Windows PC running WSL Arch.

The code lives in [`spikes/`](../spikes). The toolchain setup scripts are in [`spikes/tools/`](../spikes/tools).

## Summary

| Spike | Result | Key numbers |
|---|---|---|
| A: iroh relay through the Cloudflare tunnel | ✅ works | LAN direct 8.7–10.7 MiB/s; hole-punched in <0.4 s; relay-only ≈0.9–1.4 MiB/s |
| B: Rust ↔ Kotlin via UniFFI | ✅ works (uniffi 0.33 + cargo-ndk; **Gobley rejected**) | async call 271 ms (250 ms sleep inside); `.so` with iroh = 10.5 MB stripped |
| C: Downloads with All files access | ✅ confirmed | non-media files from other apps appear in `MediaStore.Files` only with All files access |
| C2: content-URI trigger latency (bonus) | ✅ works | worker ran ≈2.7 s after a screenshot, app in background |
| D: ntfy push wakes the app and starts a foreground service | ✅ works even in Doze + `restricted` bucket without battery exemption | push → app ≈0.9–1.1 s; push → FGS +27–94 ms; iroh online +4.4 s |

---

## A — iroh relay behind the Cloudflare tunnel

**Setup:**
- The relay is the official image `n0computer/iroh-relay:latest` (iroh 1.7), run with `--dev` (plain HTTP, QUIC address discovery off).
- It's published on `127.0.0.1:62549`, and the tunnel maps `sharezone.flander.dev` to it.
- The test tool is iroh's own `transfer` example at tag v1.7.0, built for WSL (x86_64), the phone (Android arm64, run from `/data/local/tmp`) and the Pi (aarch64 via cargo-zigbuild).
- Every run used `--no-address-lookup`, so the only rendezvous point was our relay.

| # | Peers | Path chosen | Result |
|---|---|---|---|
| A1 | phone (Wi-Fi) → WSL (behind Windows NAT) | relay for 330 ms, then **direct LAN IPv4** | 100 MiB at 8.72 MiB/s |
| A2 | same, `--relay-only` | relay (Cloudflare) | 50 MiB at **0.93 MiB/s**; RTT grows to ≈960 ms under load |
| A3 | phone (**mobile data**, CGNAT IPv4 plus global IPv6) → Pi | relay, then **direct over IPv6** in <0.2 s | 30 MiB at 1.26 MiB/s (phone's mobile upload) |
| A4 | phone (Wi-Fi) → Pi (Ethernet) | relay for 280 ms, then **direct LAN IPv6** | 100 MiB at **10.7 MiB/s** |
| A5 | phone (mobile data) → WSL (IPv4-only, behind NAT) | relay only (no STUN) | 10 MiB at 1.41 MiB/s |

**Findings:**
- The relay works through the tunnel (WebSocket at `/relay`). The first connection takes ≈0.4–0.7 s.
- IPv6 makes STUN much less important. Even phone-on-mobile ↔ home went direct. Only IPv4-only peers on both sides fell back to the relay.
- Relay throughput is ≈1 MiB/s, limited by the home upload link: every relayed byte goes up to Cloudflare and back down to the Pi. That's fine for occasional photos and poor for large videos. Adding STUN or a UDP port forward later improves the IPv4-only case.
- On Android, iroh's network monitoring (via the `netdev` crate) wants the JVM's Android context:
  - In a bare shell binary it panics. The panic is caught, so it's harmless, but noisy.
  - In the app, calling `ndk_context::initialize_android_context` once from a small JNI function fixes it (see B).
- iroh advertises VPN addresses (DNSNet's `192.0.2.1`, `2001:db8::`). That's harmless, but the core could filter documentation and test address ranges.

## B — UniFFI on Android

**Gobley rejected.**
- Its last release (0.3.7) was on 2025-10-08, and its bindgen pins `uniffi_bindgen =0.29.4`.
- uniffi itself is at 0.33.0 (2026-11-25), so using Gobley would freeze us four minor versions back.

**Used instead:**
- `cargo ndk -t arm64-v8a` builds the `.so`.
- `uniffi-bindgen generate --library` produces the Kotlin bindings from an *unstripped* host build. Library mode reads metadata symbols that `strip = true` removes.
- Gradle 9.9.4 with AGP 9.5.3 (built-in Kotlin) and JDK 21 built the app on the first try. Script: `spikes/tools/build-apk.sh`.

Results on the phone:

| Check | Result |
|---|---|
| B1: Rust `async fn` → Kotlin `suspend fun` (tokio) | ✅ 271 ms for a 250 ms sleep |
| B2: Kotlin implements a Rust trait (`#[uniffi::export(with_foreign)]`), called from tokio worker threads | ✅ 5 callbacks; JNA attaches the threads automatically |
| B3: Rust error enum → Kotlin exception (`SpikeException.Failed`) | ✅ |
| B4: iroh `Endpoint` **inside the app process**, relay = sharezone.flander.dev | ✅ bind 84 ms, online 3.3 s |
| Library load + ndk-context init | 5–11 ms |

**Sizes:**
- The release `.so` including iroh is 10.5 MB stripped (`opt-level="s"`, thin LTO).
- The debug APK is 24.6 MB.
- cargo-ndk also copies iroh's own cdylibs (`libiroh.so`, `libiroh_relay.so`), which aren't needed and should be excluded.

## C — Downloads visibility (other apps' files)

**Method:**
- Test files `sz-test.{txt,pdf,zip,png}` were created in `Download/ShareZoneSpike/` by another uid (`com.android.shell`).
- The app queried `MediaStore.Files`, `MediaStore.Downloads` and `java.io.File`, once with only the media permissions and once with `MANAGE_EXTERNAL_STORAGE` granted through appops.

| Permission state | `MediaStore.Files` under `Download/` | `MediaStore.Downloads` | test files visible |
|---|---|---|---|
| media permissions only | images and videos only | **0 rows** | `.png` only |
| **All files access** | everything (+≈150 rows in this case: PDFs, APKs, archives, folders) | all rows | `.txt` `.pdf` `.zip` `.png`, `owner=com.android.shell` |

**Verdict:** the opt-in All files access toggle is sufficient. With it, other apps' non-media downloads show up in ordinary MediaStore queries, so the same generation-cursor indexer covers them with no separate file walker.

**C2 (bonus):**
- The WorkManager content-URI trigger on Images and Video (1 s update delay, 5 s max) ran ≈2.7 s after each screenshot while the app was in the background.
- **Bug found:**
  - Screenshots are first inserted as *pending*. Querying `GENERATION_ADDED > cursor` missed one, because its `generation_added` predates publication.
  - The indexer must query `GENERATION_MODIFIED > cursor` (publishing bumps it) and de-duplicate by `(volume, _ID)`. DESIGN.md is updated.
- `am start` needs `--activity-clear-top --activity-single-top`, or the extras aren't delivered. This only affects test scripts.

## D — UnifiedPush (self-hosted ntfy) wake-up and foreground service

**Setup:**
- ntfy 2.38.4 runs on the Pi at `127.0.0.1:62550` and is reachable at `push.flander.dev`.
- The phone's ntfy app (io.heckel.ntfy) has its default server set to push.flander.dev and is battery-exempt.
- The spike app uses connector 3.3.6 (`PushService`). Registration returned the endpoint `https://push.flander.dev/up…?up=1` in **230 ms**, with Web Push keys.
- The sender (`spikes/tools/webpush_send.py`) encrypts per RFC 8291 (`aes128gcm`), as the real server will.
- On each push the app calls `startForegroundService` (`connectedDevice`) and then brings an iroh endpoint online through the relay.

| # | Phone state | Delivered | FGS start | Network in background |
|---|---|---|---|---|
| D0 | background, plaintext body | ✅ `decrypted=false` | ✅ +46 ms | ✅ iroh online +4.5 s |
| D1 | background (active bucket), not exempt, encrypted | ✅ `decrypted=true`, ≈0.9 s | ✅ +27 ms | ✅ +4.3 s |
| D2 | **screen off, forced deep Doze, `restricted` bucket, not exempt** | ✅ ≈1.1 s, `idle=true` | ✅ +39 ms | ✅ +4.5 s |
| D3 | app **force-stopped** (plus Doze) | ✅ cold start, ≈2.3 s | ✅ +94 ms | ✅ +4.5 s |
| D4 | Doze + **mobile data only** | ✅ ≈1.0 s | ✅ +45 ms | ✅ +4.4 s |

**Findings:**
- ntfy's **raise-to-foreground binding works**: the foreground service started from deep Doze without ShareZone being battery-exempt. On this phone (GrapheneOS ≈ AOSP), ShareZone's own exemption is *not* required as long as **ntfy** is exempt. OEM ROMs still need the onboarding health screen.
- Even a force-stopped app was woken, because the distributor's explicit bind un-stops it.
- From request to "ready to serve over iroh" takes ≈5.5 s, mostly iroh's `online()` net report (≈3.5 s). The transfer could start before `online()` finishes, since the relay URL is already known; optimize in M4.
- **Cloudflare blocks script User-Agents** (`Python-urllib` → 403). The ShareZone server must publish to ntfy over the Docker network (`http://ntfy:80`), not through the public hostname.

## Changes on the Pi (kept running)
`~/sharezone-spike/compose.yaml` contains:
- `relay` (iroh-relay, `127.0.0.1:62549`, which backs sharezone.flander.dev)
- `ntfy` (`127.0.0.1:62550`, which backs push.flander.dev)

ntfy currently has **no access control**: anyone can publish to topics on push.flander.dev. Add `auth-default-access` and ACLs for `up*` topics in M1.

## Changes on the phone
- Reverted: Wi-Fi, Doze, battery, standby buckets, spike app (uninstalled), test files, test screenshots, `/data/local/tmp` tools.
- Not reverted: ntfy app's **Default server = https://push.flander.dev**. The phone had locked itself, so the UI change couldn't be undone. This only affects new subscriptions and registrations.
