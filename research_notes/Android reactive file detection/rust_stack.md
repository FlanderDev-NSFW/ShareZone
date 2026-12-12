# Rust Stack for a Cross-Platform P2P File-Sharing Core (Android FFI / Linux GPUI / Pi 4 server behind Cloudflare Tunnel) — status as of Dec 2026

Method note: research done 2026-12-12 via web search + fetch of primary sources (GitHub CHANGELOGs/READMEs, project blogs, docs.rs, Cloudflare docs, developer.android.com). Some secondary sources (newsletters, third-party PRs) are used where primary docs were silent; these are flagged. Items marked "[background, unverified this session]" come from prior knowledge and were NOT re-verified; the report writer should treat them as lower-confidence or drop them.

## 1. UniFFI for Android (Rust async -> Kotlin suspend, callbacks, errors, tooling, pitfalls)

### Takeaway
UniFFI is still the default choice: v0.33.0 (2026-11-20) is current, releases are frequent (6 releases Apr–Nov 2026), async->`suspend fun` and foreign-implemented traits are supported, and tokio-backed async works via `async_runtime = "tokio"` (extended to trait exports in 0.32.0). Main caveats: still 0.x with breaking changes nearly every minor release, no built-in cancellation, JNA-based bindings by default (an experimental JNI bindgen arrived in 0.33.0), and some panic-in-drop aborts only fixed in the unreleased branch.

### Cited Findings
- Release cadence: v0.33.0 2026-11-20; v0.32.2 2026-09-22; v0.32.1 2026-09-08; v0.32.0 2026-06-30; v0.31.2 2026-06-16; v0.31.1 2026-04-10 — [uniffi-rs CHANGELOG](https://github.com/mozilla/uniffi-rs/blob/main/CHANGELOG.md)
- v0.33.0 adds an experimental JNI-based Kotlin generator `uniffi-bindgen-kotlin-jni` ("use at your own risk"); JNA bindings remain the default. Kotlin calls into Rust no longer allocate a JNA `Structure` for call status unless the call fails (perf improvement) — [CHANGELOG](https://github.com/mozilla/uniffi-rs/blob/main/CHANGELOG.md); also visible in dependabot bump notes listing "uniffi-bindgen-kotlin-jni: call async callback methods with call_void" and a fix for async fallible callbacks — [privkeyio/keep PR #1262](https://github.com/privkeyio/keep/pull/1262)
- v0.33.0 breaking changes: module name defaults to library name when package/lib names differ; Kotlin `disable_java_cleaner` renamed to `java_8_compatible`; deprecated library-mode API removed. v0.33.0 also adds `uniffi_parse_rs` (metadata by parsing Rust sources) — [CHANGELOG](https://github.com/mozilla/uniffi-rs/blob/main/CHANGELOG.md), [PR #1262](https://github.com/privkeyio/keep/pull/1262)
- v0.32.0 breaking: `--config` now expects a global config file; Kotlin call sites must pass a direct `ByteBuffer` instead of `ByteArray` for `[ByRef] bytes`; async primary constructors fail binding generation in Kotlin/Python — [CHANGELOG](https://github.com/mozilla/uniffi-rs/blob/main/CHANGELOG.md)
- v0.32.0: `#[uniffi::export(async_runtime = "tokio")]` now works on trait exports, wrapping each method future in `async_compat::Compat`; also added `#[uniffi::export(foreign)]` for foreign-only trait implementations (i.e., Kotlin implements a Rust trait) — [CHANGELOG](https://github.com/mozilla/uniffi-rs/blob/main/CHANGELOG.md)
- Async model: Rust `async fn` becomes a foreign-native future (`suspend fun` in Kotlin); "There's no requirement for a Rust event loop" — the foreign side drives polling. Async trait (callback) methods supported via `async-trait` (`#[uniffi::export]` outside `#[async_trait]`, or `[Async]` in UDL) — [UniFFI guide: Async/Future support](https://mozilla.github.io/uniffi-rs/next/futures.html)
- Cancellation: "We don't directly support cancellation in UniFFI even when the underlying platforms do" — recommended pattern is a library-level `cancel()`/flag — [UniFFI futures doc](https://mozilla.github.io/uniffi-rs/next/futures.html)
- Panics: unreleased fixes — a panic while dropping an async future is now caught instead of aborting; a panic payload that panics on drop no longer aborts — [CHANGELOG (Unreleased)](https://github.com/mozilla/uniffi-rs/blob/main/CHANGELOG.md)
- Kotlin fixes relevant to Android: v0.32.1 fixed a checksum failure on aarch64; v0.31.2 fixed async functions returning external/RustBuffer types and JNA direct-mapped u8/u16 returns; v0.33.0 fixed error-class messages for classes inheriting `Throwable` but not `Exception` — [CHANGELOG](https://github.com/mozilla/uniffi-rs/blob/main/CHANGELOG.md)
- Build tooling: Gobley ships three Gradle plugins (Cargo, UniFFI, Rust); the Cargo plugin reads SDK/NDK from the `android {}` block (`ndkVersion`) and ABIs from `abiFilters`; it can be used without UniFFI — [gobley README (fork mirror)](https://github.com/ovitrif/gobley), [awesome.ecosyste.ms gobley](https://awesome.ecosyste.ms/projects/github.com%2Fgobley%2Fgobley). `gobley-uniffi-bindgen` 0.1.0 was published Mar 3, 2025 — [lib.rs](https://lib.rs/crates/gobley-uniffi-bindgen). A competing fork `ch.ubique.uniffi.plugin` replaces the original trixnity plugins; its page says Gobley "might support newer versions of uniffi-rs" — [klibs.io Ubique plugin](https://klibs.io/project/UbiqueInnovation/uniffi-kotlin-multiplatform-bindings)
- UniFFI has its own Gradle integration page — [UniFFI Kotlin Gradle](https://mozilla.github.io/uniffi-rs/next/kotlin/gradle.html); cargo-ndk-based Gradle plugins exist as an alternative — [cargo-ndk-android-gradle](https://github.com/surban/cargo-ndk-android-gradle), [Gradle plugin portal](https://plugins.gradle.org/plugin/com.github.willir.rust.cargo-ndk-android)
- Third-party bindgens track UniFFI's breaking changes; e.g., a React Native bindgen tracking issue lists "Trait / Callback interface changes" as a breaking area (2025-10-08) — [uniffi-bindgen-react-native #316](https://github.com/jhugman/uniffi-bindgen-react-native/issues/316)

### Inferences
- Tokio runtime ownership: with `async_runtime = "tokio"` UniFFI wraps futures in `async_compat::Compat`, which lazily uses a global tokio runtime; for a P2P core with long-lived background tasks (iroh endpoint, sockets) it is cleaner to own a single `tokio::runtime::Runtime` in a `OnceLock` inside the core and expose `async fn`s that `spawn` onto it / await `JoinHandle`s, so lifecycle is explicit and not tied to Kotlin coroutine polling. [design inference]
- Because there is no FFI cancellation, design long operations (transfers) as objects with `cancel()` methods and progress delivered via a foreign trait (Kotlin listener) rather than one long `suspend fun`. [design inference from futures doc]
- Pin an exact uniffi version and the matching Gobley version; expect a migration each minor bump (0.32 and 0.33 both broke things). [inference from CHANGELOG]
- Set `panic = "unwind"` (not abort) in the Android profile so UniFFI can convert panics into Kotlin exceptions (`InternalException`); abort would kill the app process. [background, unverified this session]
- Callback-from-Rust threads: when Rust calls a Kotlin foreign trait from a tokio worker thread, JNA attaches that native thread to the JVM; Kotlin implementations must be thread-safe and must not touch UI directly (hop to `Dispatchers.Main`). [background, unverified this session]
- APK size: JNA adds its `libjnidispatch.so` per ABI plus JNA jar (order of ~1 MB+ across ABIs); the Rust `.so` dominates (typically several MB per ABI for a tokio+rustls+QUIC stack; reduce with `opt-level="z"`, `lto`, `strip`, `codegen-units=1`, and shipping only arm64-v8a/armeabi-v7a/x86_64). No measured 2026 figure found. [background, unverified this session]
- Alternatives: `jni-rs` (hand-written JNI; max control/smallest overhead but all marshalling and async glue manual) and `flapigen` (SWIG-like generator, much less active). UniFFI wins for a mid-size API surface with async + callbacks + typed errors (`#[derive(uniffi::Error)]` enums map to Kotlin sealed exception classes). The new experimental `uniffi-bindgen-kotlin-jni` may later remove the JNA dependency. [background, unverified this session for jni-rs/flapigen status]

### Gaps
- Could not confirm the latest Gobley release number/date in 2026 or its supported uniffi version (only 0.1.0 pages surfaced).
- No 2026 measurement of APK size impact or JNA vs JNI call overhead found.
- The Kotlin-specific UniFFI docs (lifetimes, async callback threading) were not fetched; Kotlin coroutine cancellation behavior with UniFFI futures not verified.
- jni-rs / flapigen current release dates not checked.

## 2. WebRTC data channels in Rust vs iroh (hole punching + relay behind Cloudflare Tunnel)

### Takeaway
webrtc-rs completed its Sans-I/O rewrite: `webrtc`/`rtc` v0.21.0 (2026-09-19) is billed as the 1.0 release candidate, with TURN, ICE-TCP, mDNS and much-improved data-channel throughput (689 Mbps single connection). str0m is a mature sans-IO stack but has no TURN client and its P2P path "has received less testing"; datachannel-rs needs a CMake/C++/OpenSSL build (NDK pain). For a native-only app (no browser peers), iroh 1.x (1.0 on 2026-06-15, 1.7.0 on 2026-12-10) is the simpler fit: dial-by-public-key, built-in hole punching, relay over HTTPS/WebSocket, official Kotlin bindings. An iroh relay can sit behind a Cloudflare Tunnel (WebSocket path works), but QUIC address discovery (UDP 7842) cannot traverse the tunnel and there are reports of configuration pitfalls.

### Cited Findings
**webrtc-rs**
- Architecture split: protocol-only Sans-I/O core `rtc` crate + thin async `webrtc` layer — [webrtc-rs/rtc](https://github.com/webrtc-rs/rtc), [webrtc README](https://github.com/webrtc-rs/webrtc/blob/master/README.md)
- Timeline: v0.17.0 (2026-01-31) feature-freeze of the old async stack and shift to building on `rtc` — [webrtc.rs blog](https://webrtc.rs/blog/2026/01/31/webrtc-v0.17.0-feature-freeze-sansio-shift.html); v0.20.0-alpha.1 (2026-03-01) — [blog](https://webrtc.rs/blog/2026/03/01/webrtc-v0.20.0-alpha.1-async-webrtc-on-sansio.html); v0.20.0-rc.1 (2026-06-30) reaches feature parity with `rtc` and adds TURN relay, ICE TCP and mDNS — [blog](https://webrtc.rs/blog/2026/06/30/webrtc-v0.20.0-rc.1-toward-stable-async-webrtc); v0.20.0 (2026-07-31) first stable release of new architecture, runtime-agnostic (Tokio and smol; async-std dropped); v0.21.0 (2026-09-19) "The 1.0 Release Candidate", API intended to stay fixed until 1.0 — [webrtc.rs blog index](https://webrtc.rs/blog/)
- Data-channel performance: guest post "From 13 Mbps to Beating Pion: How We Made webrtc-rs Data Channels Fast" (2026-07-18); v0.20.0 post cites 689 Mbps single-connection throughput; v0.21.0 fixes slow consumers dropping data-channel messages — [webrtc.rs blog](https://webrtc.rs/blog/)
- Remaining gaps per the project: browser interop testing in CI and continuous fuzzing not completed; browser test matrix has one automated cell — [webrtc.rs blog](https://webrtc.rs/blog/)
- v0.21 added a pluggable crypto provider ("Bring Your Own Crypto Provider", 2026-09-01) — [webrtc.rs blog](https://webrtc.rs/blog/)
- Secondary: a newsletter rates the crate "Trial" for production; a project page reports repo at v0.21.2 with latest commit 2026-11-30 — [Rust & AI Weekly #7](https://decebaldobrica.com/blog/2026-08-11-rust-ai-weekly-7), [hysenlabs](https://hysenlabs.com/projects/webrtc-rs-webrtc) (not verified against GitHub releases)

**str0m**
- Sans-IO; used in production as a server SFU at Lookback; the P2P path "has received less testing"; data channels and ICE supported; TURN not supported (application must obtain relayed sockets itself) — [algesten/str0m](https://github.com/algesten/str0m)
- Crypto backends: `aws-lc-rs` (default), `rust-crypto`, `openssl` (DTLS 1.2 only), `openssl-dimpl`, `apple-crypto`, `wincrypto` — [str0m README](https://github.com/algesten/str0m)
- Version: docs.rs shows releases up to at least 0.20/0.21, while a fork claims to track upstream 0.25.0 — conflicting; release dates not confirmed — [docs.rs str0m](https://docs.rs/crate/str0m/latest), [sew-str0m](https://docs.rs/sew-str0m)

**datachannel-rs (libdatachannel bindings)**
- `datachannel-sys` (up to 0.21.x) builds libdatachannel via CMake when `vendored` is enabled, then bindgen on `rtc.h`; CMake is required; a vendored option keeps OpenSSL dynamically linked — [datachannel-sys 0.21.2 build.rs](https://docs.rs/crate/datachannel-sys/0.21.2/source/build.rs), [datachannel crate](https://docs.rs/crate/datachannel/latest)
- Upstream libdatachannel lists Android among supported POSIX platforms — [libdatachannel README (mirror)](https://github.com/achingbrain/libdatachannel/blob/master/README.md)

**iroh (n0)**
- iroh 1.0 "Dial Keys, not IPs" released 2026-06-15; then 1.0.1 (06-29), 1.0.2 `iroh-relay` security fix (07-07), 1.0.3 (07-21), 1.1.0 security fixes (09-01), 1.2/1.3 (09-28), 1.4.0 "security updates and better local networking" (10-19), 1.4.2 "Security Fixes for Relays and Endpoints" (11-18), 1.5.0 (11-19), 1.6.0 "Hardening" (12-02), 1.7.0 "Post-Quantum Key Exchange by Default" (12-10) — [iroh blog](https://www.iroh.computer/blog)
- "Iroh language support" (2026-06-18) announces Swift, Kotlin, Python, JavaScript bindings — [iroh blog](https://www.iroh.computer/blog)
- Managed relays require authentication by default ("Protect your relays", 2026-07-30) — [iroh blog](https://www.iroh.computer/blog)
- Relays are stateless and "cannot read any of the traffic they handle; it's encrypted end-to-end"; self-host via the open-source relay binary — [iroh docs: Relays](https://docs.iroh.computer/concepts/relays)
- Default relay ports: HTTP 80, HTTPS 443, QUIC address discovery (QAD) UDP 7842; QAD disabled by default and requires TLS — [iroh-relay defaults.rs](https://docs.rs/crate/iroh-relay/0.98.0/source/src/defaults.rs), [iroh configuring networks](https://docs.iroh.computer/configuring-networks)
- Firewall guidance: outbound TCP 443 for relay, outbound UDP 7842 to learn public address; direct connections use OS-assigned ports — [iroh configuring networks](https://docs.iroh.computer/configuring-networks)
- iroh-relay `--dev` serves plain HTTP on 3340 without QUIC; TLS documented as `cert_mode = "Manual"` (FAQ also mentions built-in ACME) — [iroh-relay README](https://github.com/n0-computer/iroh/tree/main/iroh-relay), [iroh FAQ](https://docs.iroh.computer/about/faq)
- Behind Cloudflare Tunnel (secondary/project-level sources): a PR notes the relay must sit at the root of the public URL origin because iroh always dials `/relay`, Cloudflare needs WebSockets enabled, and no Access policy on `/relay` — [cranibox PR #17](https://github.com/fliaping/cranibox/pull/17); a config comment says to omit the `tls` block to terminate TLS at a proxy — [defradb.rs PR #1753](https://github.com/sourcenetwork/defradb.rs/pull/1753); a reverse-proxy feature request for TLS termination exists (closed) — [iroh #2179](https://github.com/n0-computer/iroh/issues/2179)
- Failure reports: some proxies block/rewrite `Upgrade: websocket` producing a 502, and iroh 1.0.0 has no non-WebSocket relay transport fallback — [outl docs: Relay](https://outl.app/docs/relay); a Cloudflare-Tunnel-in-front-of-plain-HTTP-relay setup failed with TLS `InvalidContentType` when the client dialed plain HTTP and needed a shim — [developing-today/code #10391](https://github.com/developing-today/code/issues/10391)
- Self-hosting the relay does not cover discovery (endpoint ID -> addresses), which is a separate service — [outl docs](https://outl.app/docs/relay)

### Inferences
- Use iroh unless browser peers are a requirement. iroh gives in one crate: Ed25519 endpoint IDs (= device identity, natural pinning), QUIC with TLS bound to those keys, NAT hole punching, LAN direct paths, and relay fallback. WebRTC's extra machinery (SDP, DTLS, SCTP, a STUN/TURN server you must host with UDP) buys browser interop only.
- Behind the Cloudflare Tunnel the Pi relay should be configured with no `tls` block (plain HTTP on localhost), cloudflared mapping `https://relay.example.com` -> `http://localhost:<port>`, clients configured with the `https://` relay URL (TLS terminated at Cloudflare edge). The `/relay` WebSocket path works over the tunnel; QAD (UDP 7842) cannot, so either (a) also list n0's public relays / a cheap VPS relay with QAD for address discovery, or (b) accept reduced hole-punching quality. Test with iroh 1.7 specifically, since relay protocol and config surface have changed often.
- Relayed bulk file traffic through Cloudflare's free tunnel may run into Cloudflare's acceptable-use/large-file policies and edge restarts; treat the relay as fallback and push transfers to direct paths whenever possible. (Policy text not verified; see Section 5 gaps.)
- WebRTC choice if needed later: webrtc-rs 0.21 (pure Rust, cross-compiles to Android with plain cargo-ndk, built-in TURN client) > str0m (no TURN client, P2P less tested) > datachannel-rs (CMake + C++17 + OpenSSL cross-build for each ABI).

### Gaps
- No primary iroh doc found explicitly confirming "relay behind Cloudflare Tunnel" support; evidence is from third-party PRs/issues and is mixed.
- iroh Kotlin binding package name/maturity (and whether it's suitable vs. writing our own UniFFI wrapper over the Rust core) not verified; recommendation is to keep iroh inside our Rust core and expose our own UniFFI API.
- Binary size of iroh vs webrtc-rs on Android not found.
- str0m and datachannel-rs latest release dates and Android CI status not confirmed.

## 3. LAN direct transfer: quinn (QUIC) vs TCP+TLS (rustls) vs Noise; identity pinning

### Takeaway
No Android-specific quinn-vs-TCP benchmark exists; research shows QUIC stacks (incl. quinn) generally trail kernel TCP at high bandwidth due to receiver CPU cost (up to ~15.7% vs HTTP/2), but on typical phone Wi-Fi (well under 1 Gbps) this is unlikely to be the bottleneck. If iroh is adopted, LAN transfers ride iroh's QUIC direct path for free; otherwise TCP + rustls with raw-public-key pinning is the simplest high-throughput option.

### Cited Findings
- Quinn: larger segment sizes nearly doubled throughput and cut syscalls; MsQuic outperformed Quinn under loss/reordering; Quinn efficient on stable networks — [arXiv 2504.10054](https://arxiv.org/html/2504.10054v2)
- Several QUIC implementations (quinn included in the survey) "cannot compete with TCP regarding sustained throughput performance" at high speed — [KIT benchmark](https://publikationen.bibliothek.kit.edu/1000161904/152028985)
- QUIC lags HTTP/2 by up to 15.7% throughput at higher bandwidth, attributed to receiver-side CPU overhead and lack of widespread offload — [arXiv 2310.09423](https://arxiv.org/html/2310.09423v2)
- Android UDP offload: GSO max 10 datagrams, GRO 64k buffer (same as Linux); "Android is not Linux"; `quinn-udp` is the Rust crate used for this I/O (Mozilla talk, 2025) — [Inden, Fast UDP talk 2025](https://www.ce.cit.tum.de/fileadmin/w00cgn/cm/mir-2025/talks/2025-inden-talk-fast-udp.pdf)

### Inferences
- For a LAN path, both work; quinn adds multiplexed streams (parallel chunks without head-of-line blocking), connection migration, and is what iroh uses under the hood; TCP+rustls gets kernel segmentation offload and is cheaper on CPU for one big stream.
- Identity pinning: with rustls, implement a custom `ServerCertVerifier`/`ClientCertVerifier` that accepts a self-signed cert (or RFC 7250 raw public key) only if its Ed25519 key matches the paired device key stored in the zone; mutual TLS gives both sides authentication. iroh already does exactly this (endpoint ID = TLS key). [background, unverified this session]
- Noise (`snow` crate) is viable and minimal (XX/IK patterns with static device keys) but means hand-rolling framing/flow control; not worth it if rustls or iroh is already in the binary. [background, unverified this session]

### Gaps
- No measured quinn vs TCP throughput on Android Wi-Fi found; recommend an in-house benchmark (e.g., Pixel on Wi-Fi 6 to Linux desktop) before committing.

## 4. E2E crypto building blocks (identity, zone keys, streaming encryption, audited crates)

### Takeaway
Use Ed25519 device identity keys (dalek) with X25519 for key agreement; distribute zone/group keys via pairwise sealed boxes (HPKE or X25519+XChaCha20-Poly1305) for small device groups; reserve MLS (openmls, recently audited) for large/dynamic groups. Encrypt files with a chunked STREAM construction (XChaCha20-Poly1305 via RustCrypto) or the `age` format; note `age` crate is still pre-1.0 and self-described as "beta... for testing purposes only".

### Cited Findings
- `age` crate 0.13.0 implements age-encryption.org/v1, compatible with rage and Go reference; has streaming reader/writer helpers (`stream` module), async I/O options; new post-quantum recipients (`pq`, `tagpq`) recommended for new keys, classic `x25519` "only for existing keys"; scrypt passphrase recipient; SSH recipients deprecated for encryption; plugin support behind feature flag — [docs.rs age](https://docs.rs/age/latest/age/)
- `age` stability: "all crate versions prior to 1.0 are beta releases for testing purposes only" — [docs.rs age](https://docs.rs/age/latest/age/)
- OpenMLS security audit by SRLabs (funded by Sovereign Tech Agency): 8 issues, one rated High; fixes for seven merged and published in openmls 0.8.1 and 0.7.3 (secondary copies of the OpenMLS blog) — [HN repost: OpenMLS Has Been Audited](https://hackernews-dynamic.seasondane.workers.dev/news/48291825); earlier 2026 advisories: v0.7.2 critical patches, v0.8.0 fix with breaking API changes — [Snyk](https://security.snyk.io/vuln/SNYK-RUST-OPENMLS-15248401), [GitLab advisory](https://advisories.gitlab.com/cargo/openmls/GHSA-qr9h-x63w-vqfm/)
- MLS architecture is RFC 9750 — [RFC 9750](https://www.rfc-editor.org/rfc/rfc9750.html)
- iroh 1.7.0 made post-quantum key exchange the default for transport — [iroh blog](https://www.iroh.computer/blog)

### Inferences
- Zone key distribution: for a personal "zone" of a handful of devices, pairwise sealed boxes (encrypt the zone key to each member's X25519 key; rotate on member removal) is far simpler than MLS and sufficient; MLS's value (O(log n) updates, post-compromise security) matters for dozens+ members with frequent churn, at significant complexity and an API that broke in 2026.
- Streaming file encryption: a STREAM construction (per-chunk nonce = prefix || counter || last-flag, e.g., 64 KiB chunks) with XChaCha20-Poly1305 allows random-access/resumable chunk transfer and per-chunk verification, which fits P2P chunked transfer better than wrapping the whole file in one `age` stream. RustCrypto's `chacha20poly1305` crate plus `aead::stream` provide this. [background, unverified this session]
- Audit status: `chacha20poly1305` (RustCrypto) was audited by NCC Group (2020); `ed25519-dalek`/`x25519-dalek` are widely used (curve25519-dalek had a Quarkslab audit); `ring` and `aws-lc-rs` (rustls' default provider, FIPS-validated variant) are alternatives. [background, unverified this session]
- Since transport (iroh/rustls) already encrypts, E2E file encryption is about the relay/server never seeing plaintext and about at-rest storage; derive per-file keys from the zone key with HKDF.

### Gaps
- Could not fetch primary OpenMLS blog for exact audit date/status; numbers above are from reposts.
- RustCrypto/dalek audit details not re-verified this session.

## 5. Server: axum + tokio + WebSocket behind Cloudflare Tunnel; SQLite; Pi 4 resources

### Takeaway
axum + tokio WebSockets fit well; design around Cloudflare limits: 100 MB max request body on Free/Pro (413 beyond), ~100–125 s origin read timeout for normal HTTP (524), 900 s proxy idle timeout, an unspecified WebSocket idle timeout (Enterprise-only to change), and WebSockets that get killed when Cloudflare restarts edge servers. So: chunk uploads (<100 MB, ideally a few MB), WebSocket heartbeats, and resumable transfers.

### Cited Findings
- Request body max: Free 100 MB, Pro 100 MB, Business 200 MB, Enterprise 500 MB by default; over-limit returns 413; response bodies not limited — [Cloudflare Workers limits](https://developers.cloudflare.com/workers/platform/limits), [Cloudflare error 413](https://developers.cloudflare.com/support/troubleshooting/http-status-codes/4xx-client-error/error-413), [fast.io summary](https://fast.io/resources/cloudflare-upload-limit/)
- Error 524 when origin doesn't respond within default 100 s Proxy Read Timeout — [Cloudflare 524 page](https://1508fbba.preview.developers.cloudflare.com/support/troubleshooting/http-status-codes/cloudflare-5xx-errors/error-524); contradicted by the connection-limits page listing Proxy Read Timeout 125 s (Enterprise-configurable), Proxy Write 30 s, Proxy Idle 900 s (520), TCP keep-alive interval 30 s, client HTTP/1.1 keep-alive 400 s, request headers max 128 KB — [Cloudflare connection limits](https://developers.cloudflare.com/fundamentals/reference/connection-limits/)
- With Cloudflare Tunnel, the shorter of CDN and Tunnel timeouts applies — [Cloudflare connection limits](https://developers.cloudflare.com/fundamentals/reference/connection-limits/)
- WebSockets: supported on all plans; Cloudflare closes a WebSocket when no data flows in either direction for a period (duration not stated); only Enterprise can customize idle timeout; edge code releases may restart servers, terminating WebSocket connections; recommend keepalives — [Cloudflare WebSockets](https://developers.cloudflare.com/network/websockets/)

### Inferences
- WebSocket frames are not subject to the 100 MB request-body limit (the limit applies to HTTP request bodies), so live relay streaming over a long-lived WebSocket is the right shape; send pings every ~20–30 s and implement reconnect + resume-by-chunk-index because edge restarts will happen.
- For HTTP uploads through the tunnel, use chunked PUTs of a few MB each with content hashes (also keeps each request well inside the 100–125 s read timeout).
- SQLite: `rusqlite` (sync, bundled SQLite, minimal deps, run via `spawn_blocking` or a dedicated DB thread) is lighter for a Pi; `sqlx` gives async API and compile-time-checked queries but internally runs SQLite on worker threads anyway and adds build complexity (offline query metadata). For a single-node Pi signaling/relay server either works; rusqlite + WAL mode is the leaner choice; sqlx if the team wants compile-checked SQL and a Postgres option. [background, unverified this session]
- Pi 4 (aarch64, 2–8 GB RAM): an axum/tokio server idles at a few MB RSS; throughput will be bounded by the Pi's network/cloudflared CPU and the Cloudflare tunnel rather than Rust. If the iroh relay also runs there, it is a single lightweight binary. [background, unverified this session]

### Gaps
- No primary Cloudflare doc found stating the default WebSocket idle timeout value (commonly cited as ~100 s, not verified) or any WebSocket message-size limit.
- Cloudflare's service-specific terms regarding large non-HTML/file traffic through the free CDN/Tunnel were not checked; should be verified before relying on the tunnel for bulk relay.
- No Pi 4 benchmark for axum/cloudflared throughput found.
- sqlx vs rusqlite claims not re-verified.

## 6. mDNS on Android: NsdManager vs mdns-sd; MulticastLock; Android 12+/14/17 restrictions

### Takeaway
On Android, discover/advertise with NsdManager in Kotlin and pass results into Rust through a UniFFI foreign trait; use `mdns-sd` on Linux desktop and the Pi. Since Android "T extensions 7" the system manages multicast reception for foreground apps (no MulticastLock needed); older devices need the lock. Android 17 (API 37) adds a local network permission that affects raw-socket mDNS libraries like mdns-sd when targeting API 37+.

### Cited Findings
- Before T extensions 7 (Android 12 and below, and Android 13 without the update) apps had to acquire `WifiManager.MulticastLock` to receive mDNS; since T extensions 7 the system automatically manages multicast reception for foreground apps; background apps should avoid the lock unless necessary — [NsdManager reference](https://developer.android.com/reference/android/net/nsd/NsdManager.html)
- A combined discovery-and-resolve API is available from T extensions 22 (all Android 14+ devices); docs advise SDK-extension checks rather than SDK version checks — [NsdManager reference (Kotlin)](https://developer.android.com/reference/kotlin/android/net/nsd/NsdManager)
- Local network permission: apps that access the local network "using direct or library use of raw sockets on local network addresses, for example, Multicast DNS (mDNS)" are affected; enforcement starts in Android 17 (API 37) for apps targeting it — [Android local network permission](https://developer.android.com/privacy-and-security/local-network-permission)
- Anecdotal Android 14 regression: services of the same type discoverable on Android 13 not found on 14 via NsdManager; multicast lock made no difference; JmDNS 3.5.9 worked — [community Q&A](https://coderapp.vercel.app/answer/77666800) (unconfirmed root cause)
- KDE Connect bug: long-lived MulticastLock during background discovery drains battery; proposed fix bounds discovery to a 30 s window; whether NsdManager receives multicast without the lock depends on vendor APF/offload — [KDE bug 527012](https://bugs.kde.org/show_bug.cgi?id=527012)
- `mdns-sd`: no async runtime, runs a daemon thread with `flume` channels (usable from sync or async); IPv4+IPv6; README lists macOS, Linux, Windows — Android not mentioned — [keepsimple1/mdns-sd](https://github.com/keepsimple1/mdns-sd)
- webrtc-rs `rtc` 0.7.0 added mDNS candidate support (for privacy-preserving ICE, not service discovery) — [webrtc.rs blog](https://webrtc.rs/blog/)
- iroh 1.4.0 release mentions "better local networking" — [iroh blog](https://www.iroh.computer/blog)

### Inferences
- Recommended split: Kotlin `NsdManager` (system-managed multicast, battery-friendly, future-proof for Android 17 permission model) advertising `_sharezone._udp`/`_tcp` with TXT record containing the device public-key fingerprint; Kotlin pushes discovered (host, port, pubkey) into Rust via a foreign trait; Rust then dials and verifies the key. Linux/Pi use `mdns-sd` directly in Rust. Keep a trait `Discovery` in the core so platforms plug in implementations.
- If using mdns-sd on Android anyway: acquire MulticastLock only during bounded scans, handle the Android 17 local-network permission, and expect vendor variation.
- If iroh is used, its own local discovery (mDNS-based) could replace custom mDNS on desktop/Pi; on Android the NsdManager path can feed addresses into iroh as hints. (Details of iroh's local discovery in 1.x not verified.)

### Gaps
- Whether NsdManager itself is exempt from the Android 17 local network permission was not confirmed from the fetched page.
- mdns-sd latest version/date and any Android users' reports not found.
- iroh 1.x local discovery mechanism on Android not verified.
