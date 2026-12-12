# Prior art: how open-source Android apps detect new files and run background transfers

Research date: 2026-12-12. Most findings come from reading current source on each project's default branch (fetched 2026-12-12) and are cited to the file. Behaviour may differ in older releases.

## 1. Immich Android (auto backup): detection, FGS types, known issues

### Takeaway
Immich's current native Android layer uses a **hybrid**. A one-shot WorkManager job with **content-URI triggers** (MediaStore Images and Video, internal and external) wakes the app. A **1-hour periodic WorkManager job** is the safety net. Change detection uses the **MediaStore version plus a per-volume `getGeneration()` checkpoint** rather than full rescans. Uploads run as WorkManager foreground work typed `dataSync|shortService`. Even so, users still report background backup not running on many devices (Pixel, Samsung, Xiaomi) into late 2026.

### Cited Findings
- `enqueueMediaObserver()` builds WorkManager `Constraints` with `addContentUriTrigger(..., true)` for `MediaStore.Images.Media.INTERNAL_CONTENT_URI`, `Images EXTERNAL_CONTENT_URI`, `Video INTERNAL` and `Video EXTERNAL`. It sets `setTriggerContentUpdateDelay(settings.minimumDelaySeconds)` and `setTriggerContentMaxDelay(minimumDelaySeconds * 10)`, plus an optional `setRequiresCharging`. It is enqueued with `enqueueUniqueWork(OBSERVER_WORKER_NAME, ExistingWorkPolicy.REPLACE, ...)`. Content-URI-triggered work is one-shot, so it has to be re-enqueued after each firing. — [BackgroundWorkerApiImpl.kt](https://github.com/immich-app/immich/blob/main/mobile/android/app/src/main/kotlin/app/alextran/immich/background/BackgroundWorkerApiImpl.kt)
- Safety-net periodic worker: `PeriodicWorkRequestBuilder<PeriodicWorker>(1, HOURS, 15, MINUTES)` with `ExistingPeriodicWorkPolicy.UPDATE`. The upload worker requires `setRequiresBatteryNotLow(true)` and uses `BackoffPolicy.EXPONENTIAL` starting at 1 minute. A separate "retry when connected" unique work uses `ExistingWorkPolicy.KEEP`. — [BackgroundWorkerApiImpl.kt](https://github.com/immich-app/immich/blob/main/mobile/android/app/src/main/kotlin/app/alextran/immich/background/BackgroundWorkerApiImpl.kt)
- Incremental detection (API 30+ / R extension 1), class `NativeSyncApiImpl30`:
  - It stores `MediaStore.getVersion(ctx)` and a JSON map `{volumeName -> MediaStore.getGeneration(ctx, volume)}` for every `MediaStore.getExternalVolumeNames(ctx)` in SharedPreferences.
  - A changed `getVersion()` forces a full resync (`shouldFullSync`).
  - Otherwise, for each volume whose current generation is greater than the stored one, it queries `GENERATION_MODIFIED > stored OR GENERATION_ADDED > stored`.
  - A changed set of volumes also counts as a change, which covers SD cards and USB.
  - The comment notes: "Unmounted volumes are handled in dart when the album is removed".
  - Source: [MessagesImpl30.kt](https://github.com/immich-app/immich/blob/main/mobile/android/app/src/main/kotlin/app/alextran/immich/sync/MessagesImpl30.kt)
- Manifest:
  - It overrides WorkManager's `androidx.work.impl.foreground.SystemForegroundService` with `foregroundServiceType="dataSync|shortService"`.
  - It requests `FOREGROUND_SERVICE_DATA_SYNC`, `FOREGROUND_SERVICE_LOCATION`, `READ_MEDIA_IMAGES/VIDEO/AUDIO`, `READ_MEDIA_VISUAL_USER_SELECTED` (Android 14 partial access), `ACCESS_MEDIA_LOCATION`, `MANAGE_MEDIA` and `ACCESS_BACKGROUND_LOCATION`.
  - Background location is used for Wi-Fi SSID-based rules.
  - Source: [AndroidManifest.xml](https://github.com/immich-app/immich/blob/main/mobile/android/app/src/main/AndroidManifest.xml)
- Issue #26115, "Android app does not sync photos in background despite disabled battery optimizations":
  - Opened Feb 2026 against v2.5.5. Reports came from Redmi, Pixel 7/8a/9a/10 (Android 17), Galaxy S23, Fairphone and Nothing devices.
  - Symptoms: uploads happen only while the app is in the foreground, or a brief "Checking for new assets" notification appears with no upload. Interrupted uploads restart from scratch, and some assets are on the server but still marked "not synced".
  - The maintainer pointed to notifications and dontkillmyapp.com, and said "v3.0.0 will have periodic background upload task".
  - Users kept reporting the problem after the issue was closed, up to Nov 2026.
  - Source: [immich#26115](https://github.com/immich-app/immich/issues/26115)
- Immich docs describe background backup as running periodically while the app is closed. — [Immich mobile backup docs](https://docs.immich.app/features/mobile-backup)
- Duplicates: an Immich discussion notes that metadata changes, such as edits, make a file look new and can trigger re-upload. Checksum comparison before upload is suggested. — [immich discussion #2109](https://github.com/immich-app/immich/discussions/2109)

### Inferences
- Immich's design is close to a proven template for a "recent files" detector:
  - a content-URI trigger as the wake signal
  - `getGeneration` as the cursor, with `getVersion` invalidation and per-volume maps
  - a periodic WorkManager job as the fallback
- Wake-up reliability, not detection correctness, is the remaining pain point.
- Keying the cursor by volume name is how they handle SD cards and USB OTG volumes appearing and disappearing.

### Gaps
- The exact default `minimumDelaySeconds` value was not read; it lives in `BackgroundWorkerPreferences`.
- I did not confirm how Immich filters `IS_PENDING` rows; `MEDIA_SELECTION` is defined in `NativeSyncApiImplBase`, which I did not read.
- No official root cause was published for #26115.

## 2. Nextcloud Android auto-upload and Syncthing-Android / Syncthing-Fork

### Takeaway
Nextcloud uses the **same WorkManager content-URI trigger pattern as Immich**, with a 5 s / 10 s delay. It also watches `MediaStore.Files` external, re-enqueues itself in a `finally` block, uses `triggeredContentUris` to process only the changed rows, backs this with periodic jobs, and runs uploads as `dataSync` foreground work. Syncthing-Fork runs a long-lived **`specialUse` foreground service** wrapping the native Syncthing binary, with JobScheduler-based "run conditions". The official syncthing-android was discontinued in December 2024, partly because of Google Play publishing friction.

### Cited Findings
- **Nextcloud `scheduleContentObserverJob()`:**
  - Triggers: `addContentUriTrigger` on Images (internal and external), Video (internal and external) **and `MediaStore.Files.getContentUri("external")`**, with `setTriggerContentUpdateDelay(5s)` and `setTriggerContentMaxDelay(10s)`.
  - Enqueued as unique one-time work with `REPLACE`.
  - Other constants: `DEFAULT_PERIODIC_JOB_INTERVAL_MINUTES = 15`, `PERIODIC_BACKUP_INTERVAL_MINUTES = 1 day`, plus a `schedulePeriodicAutoUpload()`.
  - Source: [BackgroundJobManagerImpl.kt](https://github.com/nextcloud/android/blob/master/app/src/main/java/com/nextcloud/client/jobs/BackgroundJobManagerImpl.kt)
- **Nextcloud `ContentObserverWork`:**
  - If `params.triggeredContentUris` is non-empty, it calls `autoUploadHelper.insertChangedEntries(folder, contentUris)` with URIs like `content://media/external/images/media/2281`. Otherwise it falls back to `insertEntries(folder)`, a full scan.
  - It skips work if `powerManagementService.isAppRestrictedByPowerSaving`.
  - It **always re-schedules itself in `finally`** and returns `Result.retry()` on exception.
  - Source: [ContentObserverWork.kt](https://github.com/nextcloud/android/blob/master/app/src/main/java/com/nextcloud/client/jobs/ContentObserverWork.kt)
- **Nextcloud foreground work:** `FileUploadWorker`, `FileDownloadWorker`, `AlbumFileUploadWorker` and `FileTransferService` all use `ForegroundServiceType.DataSync`, and the manifest declares `foregroundServiceType="dataSync"`. No `FileObserver` usage was found in the repo by code search. — [nextcloud/android code search: FileUploadWorker.kt](https://github.com/nextcloud/android/blob/master/app/src/main/java/com/nextcloud/client/jobs/upload/FileUploadWorker.kt), [AndroidManifest.xml](https://github.com/nextcloud/android/blob/master/app/src/main/AndroidManifest.xml)
- **Nextcloud on Google Play:**
  - Google revoked the all-files read/write permission for the Play build (blog dated May 13, 2025). As a result, only photos and videos could be auto-uploaded.
  - Google suggested SAF or MediaStore instead, which Nextcloud said do not fit. The F-Droid build kept the permission.
  - A May 15 update said Google offered to restore it.
  - Source: [Nextcloud blog](https://nextcloud.com/?p=310081)
- **Nextcloud issue reports:**
  - Auto-upload regressions tied to versions: broken since 3.28.1 ([#12879](https://www.github.com/nextcloud/android/issues/12879)); "No Internet connection" in 3.31.0 ([#14681](https://github.com/nextcloud/android/issues/14681)).
  - A Pixel 8 Pro on Android 14 was fixed only after granting "All Files Access". The same issue reports the SHA256 of the Android upload differing from the original file ([#12991](https://www.github.com/nextcloud/android/issues/12991)).
  - New files were not detected after creating a rule ([#17439](https://github.com/nextcloud/android/issues/17439)).
  - Forum threads report auto-upload stopping after OS updates on Android 14–16 ([help.nextcloud.com](https://help.nextcloud.com/t/android-app-no-longer-auto-uploads-pictures/229958)).
- **Syncthing-Fork (researchxxl/syncthing-android):**
  - The main service is declared `foregroundServiceType="specialUse"` with a `PROPERTY_SPECIAL_USE_FGS_SUBTYPE` justification. The text says Syncthing is a continuous file sync app that, when the user enables permanent background running, "needs to monitor file changes at every time".
  - A `SyncTriggerJobService` (JobScheduler) forwards `ACTION_SYNC_TRIGGER_FIRED` to `RunConditionMonitor`, and `JobUtils` uses `setMinimumLatency(delayInSeconds*1000)`.
  - Code search found no `FileObserver` in the Java/Kotlin wrapper.
  - Sources: [AndroidManifest.xml](https://github.com/researchxxl/syncthing-android/blob/main/app/src/main/AndroidManifest.xml), [SyncTriggerJobService.java](https://github.com/researchxxl/syncthing-android/blob/main/app/src/main/java/com/nutomic/syncthingandroid/service/SyncTriggerJobService.java), [JobUtils.java](https://github.com/researchxxl/syncthing-android/blob/main/app/src/main/java/com/nutomic/syncthingandroid/util/JobUtils.java), [RunConditionMonitor.java](https://github.com/researchxxl/syncthing-android/blob/main/app/src/main/java/com/nutomic/syncthingandroid/service/RunConditionMonitor.java)
- **Syncthing-Fork MulticastLock:** code comment: "Android 11 blocks local discovery if we did not acquire MulticastLock. The lock lets every broadcast and multicast packet on the network wake the device, so only take it when local discovery is on." The lock is reference-counted, acquired for the lifetime of the native process, and released in `finally`. — [SyncthingRunnable.java](https://github.com/researchxxl/syncthing-android/blob/main/app/src/main/java/com/nutomic/syncthingandroid/service/SyncthingRunnable.java)
- **Official syncthing-android discontinued:**
  - Announced Oct 20, 2024; the last release came with the Dec 2024 Syncthing version.
  - Reasons given: Google Play publishing had become "between hard and impossible", plus no active maintenance. Jakob Borg called Play "a further demotivating factor, not the only reason".
  - Users mention running Syncthing in bursts via Tasker (`timeout -s KILL 5m syncthing`) to save battery.
  - Source: [Syncthing forum](https://forum.syncthing.net/t/discontinuing-syncthing-android/23002)
- **Fork governance:** Catfriend1 handed the fork and its signing keys to researchxxl. Community members reported poor communication, and a separate maintainer (Nel0x) took over the Play listing. — [Syncthing forum thread](https://forum.syncthing.net/t/does-anyone-know-why-syncthing-fork-is-no-longer-available-on-github/25661/263), [Privacy Guides](https://discuss.privacyguides.net/t/syncthing-fork-syncthing-wrapper-for-android/21672/4)

### Inferences
- Two large, independent, maintained apps (Nextcloud and Immich) converged on WorkManager `addContentUriTrigger` plus a periodic fallback. Neither uses `FileObserver` for media detection. That is strong evidence it is the mainstream pattern for Android 10+.
- Nextcloud's addition of the `MediaStore.Files` external URI is how it covers non-media files, such as Downloads and documents, via MediaStore.
- Syncthing-style "always running" sync needs a `specialUse` FGS. That is fine for sideloading but a Play-review liability, which is one reason the official app died. A sideloaded app avoids Play review, but `specialUse` still requires a declared subtype.
- Syncthing's file watching happens inside the native Go binary. That suggests a Rust core could also own inotify-style watching while the FGS is up, but I found no source confirming how the Go watcher behaves on Android.

### Gaps
- No quantitative battery measurements were found for Nextcloud or Syncthing-Fork, only anecdotes.
- Current release activity of researchxxl versus Nel0x forks was not verified.

## 3. KDE Connect Android and LocalSend: background presence, LAN discovery, P2P transfer

### Takeaway
KDE Connect keeps a **persistent `connectedDevice` foreground service** with a `NetworkCallback` for non-cellular networks. It discovers peers with **UDP broadcast identity packets plus TCP connect-back**, and adds **mDNS via `NsdManager` (`_kdeconnect._udp`)**. The **MulticastLock is held only during a 30-second discovery window**. LocalSend has no always-on presence: it starts a `dataSync` foreground service only to show receive progress. Its discovery and transfer core is in **Rust** (UDP multicast bound per interface), bridged via flutter_rust_bridge. Both apps already gate LAN traffic on the new **`ACCESS_LOCAL_NETWORK`** runtime permission for Android 17+.

### Cited Findings
- **KDE Connect manifest:** `BackgroundService` has `foregroundServiceType="connectedDevice"`. The manifest declares `FOREGROUND_SERVICE_CONNECTED_DEVICE`, `CHANGE_WIFI_MULTICAST_STATE`, `RECEIVE_BOOT_COMPLETED` and a `BOOT_COMPLETED` receiver. — [AndroidManifest.xml](https://github.com/KDE/kdeconnect-android/blob/master/src/main/AndroidManifest.xml)
- **KDE Connect `BackgroundService`:**
  - Class doc: "Keeps the app running by creating a foreground notification".
  - The notification lists connected devices and can be hidden by the user (`isPersistentNotificationEnabled`).
  - It registers a `ConnectivityManager.NetworkCallback` on a non-cellular network request; `onAvailable`/`onLost` trigger `onNetworkChange` to rediscover.
  - Source: [BackgroundService.kt](https://github.com/KDE/kdeconnect-android/blob/master/src/main/java/org/kde/kdeconnect/BackgroundService.kt)
- **KDE Connect `MdnsDiscovery`:**
  - Uses `NsdManager` with service type `_kdeconnect._udp` and a `MulticastLock` named "kdeConnectMdnsMulticastLock".
  - `DISCOVERY_TIMEOUT_MILLIS = 30000`. Log: "Mdns discovery window timed out, stopping discovery to release MulticastLock".
  - Skips discovery on "untrusted" networks (`TrustedNetworkHelper`).
  - On `Build.VERSION_CODES.CINNAMON_BUN` and later it refuses to discover without `ACCESS_LOCAL_NETWORK`.
  - Source: [MdnsDiscovery.kt](https://github.com/KDE/kdeconnect-android/blob/master/src/main/java/org/kde/kdeconnect/backends/lan/MdnsDiscovery.kt)
- **KDE Connect `LanLinkProvider`:**
  - A UDP `DatagramSocket` server receives broadcast identity packets. The device ignores its own broadcast, then connects to the peer's announced `tcpPort` (validated in `MIN_PORT..MAX_PORT`).
  - Defences: `rateLimitByIp` / `rateLimitByDeviceId` (`MILLIS_DELAY_BETWEEN_CONNECTIONS_TO_SAME_DEVICE`) and dropping UDP from non-local IPs. `tcpNoDelay = true`.
  - Source: [LanLinkProvider.kt](https://github.com/KDE/kdeconnect-android/blob/master/src/main/java/org/kde/kdeconnect/backends/lan/LanLinkProvider.kt)
- **LocalSend manifest:**
  - `com.pravera.flutter_foreground_task.service.ForegroundService` with `foregroundServiceType="dataSync"`, commented "Foreground service showing the receive progress".
  - Permissions: `FOREGROUND_SERVICE_DATA_SYNC`, `READ_MEDIA_IMAGES/VIDEO`, `ACCESS_MEDIA_LOCATION`, `QUERY_ALL_PACKAGES`, `REQUEST_INSTALL_PACKAGES`, a Quick Settings tile, and `ACCESS_LOCAL_NETWORK` with the comment "Android 17+ blocks local network traffic without this runtime permission".
  - `CHANGE_WIFI_MULTICAST_STATE` does not appear in the app module manifest.
  - Source: [AndroidManifest.xml](https://github.com/localsend/localsend/blob/main/app/android/app/src/main/AndroidManifest.xml)
- **LocalSend Rust core:**
  - `packages/core/src/multicast/socket.rs` binds and joins the multicast group on **every interface** that passes filtering, IPv4 and IPv6 separately. Interfaces that fail to bind or join are skipped "so that a single" bad interface doesn't break discovery.
  - Rust is bridged into Flutter via `packages/localsend_isolates/flutter_rust_bridge.yaml` and cargokit (`rust_builder`), **not UniFFI**.
  - Sources: [socket.rs](https://github.com/localsend/localsend/blob/main/packages/core/src/multicast/socket.rs), [repo tree](https://github.com/localsend/localsend/tree/main/packages)

### Inferences
- KDE Connect's "hold the MulticastLock only during a bounded discovery window, re-trigger on network change" is the battery-conscious pattern. Syncthing-Fork holds it for the process lifetime and warns about the wake cost.
- Using both UDP broadcast and mDNS gives redundancy on networks or OEMs where one path fails.
- `connectedDevice` is the FGS type an always-present LAN peer app has chosen. On Android 14+ that type requires one of a set of runtime prerequisites; KDE Connect declares `CHANGE_WIFI_MULTICAST_STATE`, which satisfies it. That is an inference from the Android 14 FGS rules, not from KDE docs.
- LocalSend shows that a "send when opened / receive with FGS" model avoids most kill problems, at the cost of no background presence.
- `ACCESS_LOCAL_NETWORK` (Android 17) is a new runtime gate. A new app targeting future SDKs must request it, and both projects already handle it.
- LocalSend's Rust core binds multicast on each interface itself. On Android this likely still needs a Java-side `MulticastLock` to receive multicast with the screen off. I could not confirm where or whether LocalSend acquires one; a Flutter plugin may add it.

### Gaps
- How KDE Connect behaves when the user hides the persistent notification, and its kill-rate reports, were not researched.
- Whether LocalSend acquires a MulticastLock (possibly in a plugin) was not confirmed.
- The exact KDE Connect UDP port (1716 historically) was not re-verified in current source.

## 4. Other backup/sync apps and push-wake reliability (Ente, PhotoSync, FolderSync, Proton Drive, Molly/UnifiedPush, Tusky/Element)

### Takeaway
Molly's UnifiedPush support works through **MollySocket**, a server that connects to Signal as a linked device and sends a UnifiedPush wake-up, so the phone needs no persistent socket. User battery reports are mixed and anecdotal. Wake reliability depends on giving the **distributor app** unrestricted battery. Molly also keeps a `remoteMessaging` foreground-service fallback (`IncomingMessageObserver`). The other apps on the list were not researched in depth.

### Cited Findings
- **MollySocket** acts like a linked device without encryption keys, connected to the Signal server. When an encrypted event arrives it sends a UnifiedPush wake-up. — [mollysocket README](https://docs.rs/crate/mollysocket/1.7.1/source/README.md)
- **Molly manifest:** `IncomingMessageObserver$ForegroundService`, `KeyCachingService` and `WipeMemoryService` are typed `remoteMessaging`. Several services are typed `dataSync`. Permissions include `REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`, `RECEIVE_BOOT_COMPLETED` and `NEARBY_WIFI_DEVICES` (`neverForLocation`). There are UnifiedPush activities (`im.molly.unifiedpush...MollySocketQrScannerActivity`, `UnifiedPushDefaultDistributorLinkActivity`). — [AndroidManifest.xml](https://github.com/mollyim/mollyim-android/blob/main/app/src/main/AndroidManifest.xml)
- **Battery with UnifiedPush:** one user reports about half a day of extra battery versus the websocket; others see no significant improvement; one bug report says the websocket stayed open even with UnifiedPush enabled. — [GrapheneOS forum](https://discuss.grapheneos.org/d/37-mollyim/53), [GrapheneOS forum: battery drain](https://discuss.grapheneos.org/d/18325-molly-and-battery-drain)
- **Distributor setup:** the distributor must be given "unrestricted" battery and background activity, or wake-ups may be dropped while idle. — [NixOS wiki: MollySocket](https://wiki.nixos.org/wiki/MollySocket)
- **Ente Photos:** the Android app manifest declares `RECEIVE_BOOT_COMPLETED`. No `foregroundServiceType` appears in the app-module manifest, so plugins presumably supply it in the merged manifest. — [AndroidManifest.xml](https://github.com/ente-io/ente/blob/main/mobile/apps/photos/android/app/src/main/AndroidManifest.xml)
- **Ente duplicates:** a user reported Ente not recognising photos already in the cloud as the same files on the phone; dedup relies on name plus hash. — [answeroverflow thread](https://www.answeroverflow.com/m/1416050625614975017)

### Inferences
- For a P2P app with no central server, UnifiedPush-style wake requires some always-on rendezvous component, such as a desktop peer or self-hosted relay acting as the "MollySocket". Without one, the phone needs its own FGS.
- Battery gains from push wake are real but modest and device-dependent. Reliability is bounded by the distributor app's own background exemption.

### Gaps
- PhotoSync, FolderSync and Proton Drive are closed-source or were not examined. No source-level findings.
- Tusky and Element UnifiedPush reliability write-ups were not found in the time available.
- Ente's detection mechanism was not determined; it likely uses the Flutter `photo_manager` plugin plus `workmanager`, but this is unverified.

## 5. Rust via UniFFI (or similar) on Android in production

### Takeaway
UniFFI-generated Kotlin bindings ship in production in **Element X (matrix-rust-sdk)**, **Bitwarden (sdk-internal)** and **Firefox for Android (Mozilla application-services)**. LocalSend uses Rust through **flutter_rust_bridge** instead. Publicly documented pain points are mostly release-integration churn and occasional crashes after UniFFI upgrades. I found no detailed first-hand retrospectives.

### Cited Findings
- **Element X:** Element X Android uses matrix-rust-sdk through `matrix-sdk-ffi` UniFFI bindings, shipped as an AAR from `matrix-rust-components-kotlin` and published to Maven (`org.matrix.rustcomponents:sdk-android`). — [element-x-android](https://github.com/element-hq/element-x-android), [matrix-rust-components-kotlin](https://www.github.com/matrix-org/matrix-rust-components-kotlin), [Maven Central](https://central.sonatype.com/artifact/org.matrix.rustcomponents/sdk-android)
- **UniFFI async:** FOSDEM 2024 slides note that UniFFI needs integration with the foreign language's runtime, and that async support was added for the Matrix SDK. — [FOSDEM 2024 slides](https://archive.fosdem.org/2024/events/attachments/fosdem-2024-3283-the-state-of-the-matrix-rust-sdk-in-2023/slides/22921/FOSDEM_State_of_Rust_SDK_in_2023_eFY77Fu.pdf)
- **Bitwarden:** mobile bindings are generated with UniFFI from `sdk-internal`, published to GitHub Packages, and pulled into bitwarden/android by automated PRs (`sdlc-sdk-update`). — [Bitwarden contributing docs: Internal SDK](https://contributing.bitwarden.com/architecture/sdk/internal), [bitwarden_uniffi docs](https://sdk-api-docs.bitwarden.com/bitwarden_uniffi/index.html)
- **Mozilla:** application-services, consumed mainly by Fenix and Firefox iOS, uses UniFFI. A recent Bugzilla report associates a Fenix nightly crash with the vendored app-services upgrade to UniFFI 0.32; this is not a confirmed root cause. — [application-services book](https://mozilla.github.io/application-services/book/print.html), [Bugzilla 2035575](https://bugzilla.mozilla.org/show_bug.cgi?id=2035575)
- **Gradle integration:** UniFFI documents Kotlin/Gradle integration. — [UniFFI Gradle docs](https://mozilla.github.io/uniffi-rs/latest/kotlin/gradle.html)
- **LocalSend** bridges its Rust core with flutter_rust_bridge and cargokit. — [LocalSend repo](https://github.com/localsend/localsend/tree/main/packages)

### Inferences
- The proven split is: the Rust core owns protocol, crypto, discovery sockets and transfer; Kotlin owns Android lifecycle (WorkManager, FGS, MediaStore, NetworkCallback, MulticastLock). Element X, Bitwarden and LocalSend all follow this split, and no app found drives Android lifecycle APIs from Rust.
- Pin the UniFFI version and upgrade deliberately, given the upgrade-related crash reports.

### Gaps
- No first-hand blog posts were found on UniFFI pain points such as build times, debugging across FFI, or coroutine cancellation.
- Ente and Proton Rust usage on Android was not verified.

## 6. Common pitfalls from issue trackers (duplicates, IS_PENDING, OEM screenshot paths, SD cards, permission revocation, Android 14 partial access)

### Takeaway
The documented pitfalls fall into five groups:
- metadata or hash changes causing re-upload duplicates
- files seen before they finish writing (`IS_PENDING`)
- multiple storage volumes
- Google Play rejecting broad storage permissions, which a sideloaded app avoids
- user-chosen partial media access on Android 14+

OEM background killing is the most cited cause of "missed" backups.

### Cited Findings
- **Duplicates from edits:** metadata edits cause duplicate uploads in Immich; checksums are recommended. — [immich discussion #2109](https://github.com/immich-app/immich/discussions/2109)
- **Hash mismatch:** a Nextcloud Android upload produced a SHA256 different from the original, while a web upload matched. — [nextcloud#12991](https://www.github.com/nextcloud/android/issues/12991)
- **Ente dedup:** Ente dedup by name plus hash failed to match already-uploaded photos. — [answeroverflow](https://www.answeroverflow.com/m/1416050625614975017)
- **`IS_PENDING`:** added in Android 10; pending items can be excluded from queries. I found no issue directly linking `IS_PENDING` to duplicates. — [CommonsWare: Scoped Storage Stories](https://commonsware.com/blog/2020/04/04/scoped-storage-stories-mediastore-metadata-madness.html); Syncthing users also discuss `.pending-` files in [Syncthing forum](https://forum.syncthing.net/t/pending-files/19649)
- **Volumes:** Immich handles multiple volumes by keying generation per `MediaStore.getExternalVolumeNames()` entry and treating a changed volume set as a change. — [MessagesImpl30.kt](https://github.com/immich-app/immich/blob/main/mobile/android/app/src/main/kotlin/app/alextran/immich/sync/MessagesImpl30.kt)
- **Android 14 partial access:** under Selected Photos Access, the user may grant only some media. Apps should declare `READ_MEDIA_VISUAL_USER_SELECTED` to manage re-selection, and the grant can change while the app runs. Immich declares it. — [Android 14 partial access](https://developer.android.com/about/versions/14/changes/partial-photo-video-access), [Immich manifest](https://github.com/immich-app/immich/blob/main/mobile/android/app/src/main/AndroidManifest.xml)
- **Play storage policy:** Play policy removed all-files access from the Nextcloud Play build (2025), limiting auto-upload to media. F-Droid builds were unaffected. — [Nextcloud blog](https://nextcloud.com/?p=310081)
- **OEM kills:** the Immich maintainer points users to dontkillmyapp.com and singles out Xiaomi as particularly restrictive. Reports span Pixel and Samsung too. — [immich#26115](https://github.com/immich-app/immich/issues/26115)
- **Version regressions:** Nextcloud auto-upload regressions are tied to specific versions. — [nextcloud#12879](https://www.github.com/nextcloud/android/issues/12879), [nextcloud#14681](https://github.com/nextcloud/android/issues/14681)

### Inferences
- Use a stable identity for dedup: `(volume, _ID)` plus size and modified time, then a content hash computed after `IS_PENDING` = 0. Filter `IS_PENDING = 1` in queries, or rely on the default exclusion, and re-check on the next generation bump.
- Never assume a single screenshots path: OEMs use `DCIM/Screenshots` versus `Pictures/Screenshots`. Query MediaStore by `RELATIVE_PATH` or `BUCKET_DISPLAY_NAME` patterns rather than hardcoding paths. This is inference; I found no specific issue citation in this pass.
- Re-check permission state on every worker run, because users can revoke or narrow the grant (partial access) at any time.

### Gaps
- No specific issue was found documenting OEM screenshot path differences; general knowledge suggests DCIM versus Pictures variants.
- No issue was found documenting SD-card generation counters resetting on remount. The `getVersion()` invalidation in Immich hints at handling for MediaStore database resets.
- No quantitative data on missed-file rates.
