# Android background execution for a push-woken, sideloaded P2P file-sharing app (minSdk 29, targetSdk 35/36; Android 10-17)

Scope: how to wake the app with UnifiedPush (self-hosted ntfy), then legally run a transfer that lasts seconds to minutes in the background. Researched 2026-12-12. Android 17 (API 37) is out, so its target-37 changes are included as forward-looking caveats.

API-level legend used below:
- "device >= X": applies when running on Android X regardless of targetSdk.
- "target >= X": applies only when the app's targetSdk is X or higher.

---

## 1. UnifiedPush + self-hosted ntfy: delivery, latency, battery, Doze, and whether the receiving app gets an FGS-start exemption

### Takeaway
ntfy (as the UnifiedPush distributor) keeps its own persistent connection through a permanent foreground service, then hands each message to your app as an explicit broadcast. Unlike FCM high-priority messages, an ordinary broadcast from another app is not an FGS-start exemption. The UnifiedPush Android spec (AND_3.x) closes this gap: the distributor MUST give the receiving app foreground importance for 5 seconds. A non-system distributor does this by binding to the app's `RAISE_TO_FOREGROUND` service, which the spec says lets the app "start a foreground service from the background without unrestricted battery usage rights". The most robust approach is still to also ask the user to set your app to "Unrestricted" battery, since that is an official Android FGS-start exemption.

### Cited Findings
**Delivery mechanics (ntfy Android app)**
- ntfy's "instant delivery" runs as a foreground service with a permanent notification, so messages arrive while the phone is dozing. Without it, messages can be delayed "sometimes many minutes, or even hours later." — [ntfy docs: Phone](https://docs.ntfy.sh/subscribe/phone/)
- FCM is used only for the ntfy.sh host in the Google Play build. Self-hosted servers don't use FCM, and the F-Droid build has no FCM and always uses instant delivery. — [ntfy docs: Phone](https://docs.ntfy.sh/subscribe/phone/)
- ntfy can act as a UnifiedPush distributor pointed at a self-hosted server. — [ntfy docs: Phone](https://docs.ntfy.sh/subscribe/phone/)
- Battery: a self-hosted server, instant delivery or the F-Droid build requires a constant connection. The author reports it "consumes about 0-1% of battery in 17h of use" on his phone (anecdotal, single device). — [ntfy FAQ](https://docs.ntfy.sh/faq/)

**UnifiedPush Android spec (AND_3.1.0)**
- The distributor forwards each push with the broadcast action `org.unifiedpush.android.connector.MESSAGE`. Extras are `token` and `bytesMessage`, plus an optional `id`; when `id` is present the app must acknowledge, and the distributor MAY retry unacknowledged messages. — [UnifiedPush Android spec](https://unifiedpush.org/developers/spec/android/)
- Urgency: "The distributor SHOULD follow the push message urgency as defined in RFC8030, section 5.3". If no urgency is given, it is treated as normal. Levels are very-low, low, normal and high: very-low is delivered only on power and Wi-Fi, and high is delivered even on low battery. — [UnifiedPush Android spec](https://unifiedpush.org/developers/spec/android/)
- **Foreground raise:** "The distributor MUST raise the application to the foreground importance for 5 seconds when sending this intent." There are two ways to do this:
  - (1) Privileged functions, only if the distributor is a system app: the `setTemporaryAppAllowlist` broadcast option, or `PowerExemptionManager.addToTemporaryAllowList`.
  - (2) Binding with foreground importance to the app's service with action `org.unifiedpush.android.connector.RAISE_TO_FOREGROUND`, which the app "MUST expose". "The distributor MAY bind to this service during 5 seconds". "This allows the application to start a foreground service from the background without unrestricted battery usage rights."
  - [UnifiedPush Android spec](https://unifiedpush.org/developers/spec/android/)
- Encryption is mandatory in the spec: the message "MUST be an encrypted content that follows RFC8291" (Web Push). The payload is 1-4096 bytes, so at most 3993 bytes of cleartext. VAPID keys are P-256 uncompressed, base64url (87 chars). If the server requires VAPID and the app gives none, registration fails with `VAPID_REQUIRED`. — [UnifiedPush Android spec](https://unifiedpush.org/developers/spec/android/)

**Connector library (2024-2026 state)**
- Maven coordinates are `org.unifiedpush.android:connector:{VERSION}`, package `org.unifiedpush.android.connector`.
- Apps now extend `PushService`, a service with action `org.unifiedpush.android.connector.PUSH_EVENT` and `exported=false`. This replaces the 2.x `MessagingReceiver` BroadcastReceiver.
- `UnifiedPush.register(context, messageForDistributor, vapid)` takes a VAPID key. There are new distributor-resolution helpers (`tryUseCurrentOrDefaultDistributor`, etc.).
- The library depends on Tink; force `tink-android:1.20.0` if there is a conflict.
- [UnifiedPush connector KDoc](https://unifiedpush.org/kdoc/connector/)
- The latest android-connector tag seen is 3.3.6, dated 2026-11-18. — [Codeberg android-connector](https://codeberg.org/UnifiedPush/android-connector)
- The old 2.x API was `MessagingReceiver.onMessage(context, message, instance)`, with artifact `com.github.UnifiedPush:android-connector:2.2.0` from JitPack. — [e Foundation ntfy-android commit](https://gitlab.e.foundation/e/os/ntfy-android/-/commit/6e484df145e2b50077b53b736258fbe4557bd8c5)
- A downstream project (FMD) describes the 3.x migration goal as "implement a PushService that the distributor can bind to to raise ... to the foreground". — [FMD issue #394](https://gitlab.com/fmd-foss/fmd-android/-/work_items/394)
- The UnifiedPush example app has an option, "Foreground service on message", that "must work even if the example application has optimized battery, and is in the background". — [UnifiedPush android-example](https://codeberg.org/maximiliangalanis/android-example)
- Project history (Jan 2026 retrospective):
  - Specs were moved toward requiring RFC 8291 encryption and RFC 8292 VAPID, driven by COVESA's needs.
  - The maintainer went full-time at the end of 2024.
  - NLnet funded fallback/migration when a self-hosted server is down.
  - Sunup is a new distributor built on Mozilla autopush.
  - [F-Droid: 5 years of UnifiedPush](https://f-droid.org/ru/2026/01/08/unifiedpush-5-years.html)

**Contrast with FCM**
- Receiving an FCM high-priority message is an FGS-start exemption. However, the system may downgrade high-priority messages that don't lead to user-visible content, and then starting the FGS throws `ForegroundServiceStartNotAllowedException`. — [Android: FGS background-start restrictions](https://developer.android.com/develop/background-work/services/fgs/restrictions-bg-start)
- Android's 2026 docs now describe FCM "v2" message types: `RemoteNotification` for user-facing, time-sensitive notifications (wakes the app in Doze with temporary network and partial wakelock), and `BackgroundSync` for non-urgent syncs ("intentionally low priority and may be delayed or throttled"). The docs call v1 high priority deprecated. — [Android: Doze and App Standby](https://developer.android.com/training/monitoring-device-state/doze-standby); [App Standby Buckets](https://developer.android.com/topic/performance/appstandby)

### Inferences
- Push wake path: the distributor (ntfy, already running an FGS with network) receives the message even in Doze. It then broadcasts to your app; with connector 3.x the broadcast goes to your `PushService`, and the connector decrypts the payload.
- Without the spec's raise-to-foreground binding, your app is a background app that receives a broadcast from another app. That is not on Android's FGS-start exemption list (see section 2), so `startForegroundService()` from `onMessage` would throw on Android 12+ for target >= 31, unless the user has made your app "Unrestricted".
- The `RAISE_TO_FOREGROUND` binding works through process importance. A distributor running an FGS that binds with foreground importance appears to raise the bound app's process state enough to qualify for the AOSP-internal binding-based FGS-start allowance. This mechanism is NOT on the public developer.android.com exemption list, so treat it as best-effort. It depends on:
  - the connector version (3.x),
  - the distributor version actually implementing AND_3,
  - OEM behaviour.
- Payload limit (about 4 KB cleartext): send only a small "request" (peer ID, file ID, rendezvous info). The file itself must flow over the P2P channel.
- Latency is not quantified in any source found. With an FGS-backed websocket or JSON-stream connection it should be near real time, limited mainly by the network and the server's keepalive. This is unverified.

### Gaps
- No published latency figures for ntfy/UnifiedPush delivery under Doze.
- Could not confirm in ntfy release notes which ntfy Android version implements the AND_3 `RAISE_TO_FOREGROUND` binding, or whether it binds with `BIND_IMPORTANT` or foreground flags.
- Could not find the connector 3.x KDoc for `PushService` callbacks (`onMessage(PushMessage, instance)`, `onNewEndpoint`, etc.). The KDoc index fetched didn't list them.
- Could not confirm the current status of the "embedded FCM distributor" (`org.unifiedpush.android:embedded-fcm-distributor`). It wasn't mentioned in the pages fetched.
- Could not find AOSP code confirming which bind flags grant the FGS-start capability to a bound app.

---

## 2. Foreground-service start-from-background restrictions (Android 12+) and exemptions; broadcasts from another app; exact alarms; expedited WorkManager

### Takeaway
For target >= 31 on Android 12+ devices, a background app can start an FGS only under listed exemptions. A broadcast from another app (the distributor) is not one of them. The exemptions realistic for a sideloaded app are:
- the user turning off battery optimization ("Unrestricted"),
- the user tapping a notification or widget,
- the app being visible,
- an FCM high-priority message (not applicable here).

Exact alarms only qualify "to complete an action that the user requests", so they are not a push-wake path. Expedited WorkManager doesn't need an FGS on Android 12+, but it is quota-limited (minutes per 24h by bucket) and is not a way to escalate to an FGS.

### Cited Findings
- Target >= 31 (Android 12): starting an FGS while in the background throws `ForegroundServiceStartNotAllowedException` unless exempt. When app A starts app B's FGS, the restriction applies only if **both** target 12+. — [FGS bg-start restrictions](https://developer.android.com/develop/background-work/services/fgs/restrictions-bg-start)
- Full official exemption list:
  - transition from a user-visible state (activity);
  - the app can start an activity from the background (BAL), except merely having an activity in an existing task's back stack;
  - FCM high-priority message;
  - user action on a related UI element (bubble, notification, widget, activity);
  - an exact alarm "to complete an action that the user requests";
  - the app is the current IME;
  - geofencing or activity-recognition transition events;
  - `BOOT_COMPLETED`, `LOCKED_BOOT_COMPLETED` or `MY_PACKAGE_REPLACED` (with type restrictions on target >= 35);
  - `TIMEZONE_CHANGED`, `TIME_CHANGED` or `LOCALE_CHANGED`;
  - NFC `ACTION_TRANSACTION_DETECTED`;
  - device owner or profile owner and certain system roles;
  - Companion Device Manager with `REQUEST_COMPANION_START_FOREGROUND_SERVICES_FROM_BACKGROUND` or `REQUEST_COMPANION_RUN_IN_BACKGROUND`;
  - **"The user turns off battery optimizations for your app."**;
  - holding `SYSTEM_ALERT_WINDOW`. On target >= 35 this also requires a currently visible overlay window.
  - [FGS bg-start restrictions](https://developer.android.com/develop/background-work/services/fgs/restrictions-bg-start)
- While-in-use permission types (camera, microphone, location, body sensors) cannot be *created* from the background even when an exemption applies. On device >= 14 this throws a `SecurityException` at creation. This doesn't affect dataSync, connectedDevice or shortService. — [FGS bg-start restrictions](https://developer.android.com/develop/background-work/services/fgs/restrictions-bg-start)
- shortService: if the app isn't visible and isn't exempt, "any attempt to start another foreground service, regardless of type, causes a `ForegroundServiceStartNotAllowedException`". So shortService is not a loophole. — [FGS types](https://developer.android.com/develop/background-work/services/fgs/service-types)
- Scheduling a UIDT job from the background requires the BAL (background activity launch) conditions, which "are **not** the same as" the FGS-start exemptions. If they aren't met, `schedule()` returns `RESULT_FAILURE`. — [UIDT guide](https://developer.android.com/develop/background-work/background-tasks/uidt)
- Expedited work (WorkManager 2.7+, `setExpedited(OutOfQuotaPolicy...)`):
  - It is governed by a system execution-time quota "based on the standby bucket and process importance", is "less likely" to be affected by Doze or Battery Saver, and starts immediately if load allows.
  - Before Android 12, WorkManager may run it as an FGS, so `getForegroundInfo()` must be implemented or it crashes. On Android 12+ it runs as an expedited JobScheduler job.
  - `setForeground()` "might throw an exception if the launch was restricted".
  - Out-of-quota policies are `RUN_AS_NON_EXPEDITED_WORK_REQUEST` and `DROP_WORK_REQUEST`.
  - [WorkManager: define work](https://developer.android.com/develop/background-work/background-tasks/persistent/getting-started/define-work)
- Google explicitly suggests expedited work when "scheduling the work in response to a broadcast, exact-alarm, or high-priority FCM message". — [Data transfer options](https://developer.android.com/develop/background-work/background-tasks/data-transfer-options)
- Doze: `setAndAllowWhileIdle`/`setExactAndAllowWhileIdle` can fire at most once per 9 minutes per app. The power-details table says while-idle alarms are limited to 7 per hour in Doze. — [Doze and App Standby](https://developer.android.com/training/monitoring-device-state/doze-standby); [Power management limits](https://developer.android.com/topic/performance/power/power-details)

### Inferences
- Device 29-30 (Android 10/11), and any device when target < 31: there is no FGS bg-start restriction, so `startForegroundService()` from a broadcast or service works. The service must call `startForeground()` within about 5 seconds; that window is general Android knowledge, not re-verified here.
- Device >= 12 with target >= 31: the decision tree on push is:
  1. `PowerManager.isIgnoringBatteryOptimizations(pkg)` is true → start the FGS directly (exemption).
  2. Else, if the distributor performed the AND_3 raise-to-foreground → try the FGS start and catch `ForegroundServiceStartNotAllowedException`.
  3. Else → fall back to an expedited WorkManager job, which gets about 10-30 minutes per 24h depending on bucket, plus a "tap to share" notification. A notification tap is a valid FGS-start exemption.
- Exact alarms are not useful here: they don't help react to a push, and the exemption is scoped to user-requested actions.

### Gaps
- No official documentation of a per-app grace period for FGS start after a binding from an FGS-holding app (the AOSP "binding" allowance). It would need AOSP `ActiveServices` source review.
- Exact quota minutes for expedited jobs on Android 16 under the new "top-started/FGS" accounting are not published beyond the table in section 4.

---

## 3. FGS types on Android 14+ (dataSync, connectedDevice, mediaProcessing, shortService), Android 15 timeouts, Android 16 job/UIDT changes; best fit for (a) serve, (b) user download, (c) auto-pull

### Takeaway
- **(a) Serving a requested file to a peer**: use an FGS of type `connectedDevice` (documented for "transferring data to a locally connected device, by a USB connection, NFC, or a local internet connection", with no time cap) or `dataSync` (6h/24h cap on target >= 35, ample for seconds to minutes). `shortService` is suitable only if transfers reliably finish under about 3 minutes.
- **(b) User-initiated download**: use a UIDT job on device >= 14 (API 34), and a WorkManager long-running worker with a `dataSync` FGS on 29-33.
- **(c) Auto-pull of new files**: use expedited WorkManager, then regular WorkManager. If the app is "Unrestricted", a `dataSync` FGS started on push is also permissible.

### Cited Findings
**Type declaration (device >= 14 / target >= 34)**
- Each FGS must declare a type in the manifest and hold `FOREGROUND_SERVICE` plus the type-specific `FOREGROUND_SERVICE_*` permission. — [FGS types](https://developer.android.com/develop/background-work/services/fgs/service-types)

**connectedDevice**
- Permission: `FOREGROUND_SERVICE_CONNECTED_DEVICE`.
- Prerequisite, at least one of:
  - declare `CHANGE_NETWORK_STATE`, `CHANGE_WIFI_STATE`, `CHANGE_WIFI_MULTICAST_STATE`, `NFC` or `TRANSMIT_IR`;
  - be granted a runtime permission: `BLUETOOTH_CONNECT`, `BLUETOOTH_ADVERTISE`, `BLUETOOTH_SCAN` or `UWB_RANGING`;
  - call `UsbManager.requestPermission()`.
- Description: "Interactions with external devices that require a Bluetooth, NFC, IR, USB, or network connection."
- [FGS types](https://developer.android.com/develop/background-work/services/fgs/service-types)
- Google's data-transfer guide lists connectedDevice for "Transferring data to a locally connected device, by a USB connection, NFC, or a local internet connection". — [Data transfer options](https://developer.android.com/develop/background-work/background-tasks/data-transfer-options)

**dataSync**
- Permission: `FOREGROUND_SERVICE_DATA_SYNC`, no runtime prerequisite. Use cases include upload/download, import/export, local file processing, and "Transfer data between a device and the cloud over a network". — [FGS types](https://developer.android.com/develop/background-work/services/fgs/service-types)
- Target >= 35: dataSync services may run a total of 6h per 24h, shared across all of the app's dataSync services. Then `Service.onTimeout(int,int)` (new in API 35) is called and the service has "a few seconds" to call `stopSelf()`, or the app gets a `RemoteServiceException` ("did not stop within its timeout").
  - Once exhausted, new dataSync starts throw `ForegroundServiceStartNotAllowedException` ("Time limit already exhausted...").
  - The timer resets when the user brings the app to the foreground.
  - Test with `adb shell am compat enable FGS_INTRODUCE_TIME_LIMITS <pkg>` and `device_config put activity_manager data_sync_fgs_timeout_duration <ms>`.
  - [Android 15 behavior changes](https://developer.android.com/about/versions/15/behavior-changes-15)
- Target >= 35: `BOOT_COMPLETED` receivers cannot launch dataSync, camera, mediaPlayback, phoneCall or mediaProjection FGS. microphone has been restricted since 14. — [Android 15 behavior changes](https://developer.android.com/about/versions/15/behavior-changes-15)
- Google's current data-transfer decision table no longer lists dataSync. It lists WorkManager, UIDT, FGS (connectedDevice, shortService, mediaProcessing) and specific APIs, and links to "Alternatives to data sync foreground services". — [Data transfer options](https://developer.android.com/develop/background-work/background-tasks/data-transfer-options)

**mediaProcessing (target >= 35)**
- Permission: `FOREGROUND_SERVICE_MEDIA_PROCESSING`. It is for transcoding and other media-asset operations, with the same 6h/24h shared limit and `onTimeout`. On Android 14 and lower, `onTimeout` isn't available and the app is cached at the timeout. Not appropriate for generic file serving. — [FGS types](https://developer.android.com/develop/background-work/services/fgs/service-types)

**shortService (device >= 14)**
- No type permission is needed.
- It runs for about 3 minutes from `startForeground()`. It cannot be sticky and cannot start other FGS.
- At the timeout `onTimeout()` is called, and if the service isn't stopped the app gets an ANR, "even if it has other valid foreground services".
- An "Unrestricted" battery setting still doesn't lift the shortService timeout.
- It can be extended by calling `startForeground` again only if the app is visible or exempt. On Android 13 and below there is no timeout.
- [FGS types](https://developer.android.com/develop/background-work/services/fgs/service-types)

**specialUse**
- Permission: `FOREGROUND_SERVICE_SPECIAL_USE` plus a `PROPERTY_SPECIAL_USE_FGS_SUBTYPE` manifest property. It is reviewed only in the Play Console, which is irrelevant for sideloading but is a valid catch-all. — [FGS types](https://developer.android.com/develop/background-work/services/fgs/service-types)

**UIDT (device >= 14 / API 34)**
- Built with JobScheduler `JobInfo.Builder.setUserInitiated(true)`, the manifest permission `RUN_USER_INITIATED_JOBS`, and a recommended `setEstimatedNetworkBytes()` (updatable with `updateEstimatedNetworkBytes()`). It must call `JobService.setNotification()` while running.
- It "start[s] immediately, and may be able to run for an extended period of time as system conditions allow".
- It is unaffected by App Standby bucket quotas, but is stopped if:
  - a constraint is no longer met,
  - it has run "longer than necessary",
  - the device is in a thermal state,
  - the process is killed for low memory.
- Users can stop it from Task Manager, which kills the process without calling `onStopJob`.
- It must be scheduled while the app is visible or meets the BAL conditions; otherwise `RESULT_FAILURE`.
- There is no Jetpack/WorkManager support; the docs recommend gating on API 34 and falling back to a WorkManager FGS worker.
- [UIDT guide](https://developer.android.com/develop/background-work/background-tasks/uidt)

**Android 16 (device >= 16, all apps)**
- Regular and expedited job runtime quotas now apply:
  - to apps in the active bucket ("generous runtime quota"),
  - to jobs started while the app was top or visible that continue after it leaves,
  - to jobs running concurrently with an FGS.
- This affects WorkManager, JobScheduler and DownloadManager. "If you're leveraging jobs for user initiated data transfer, consider using user initiated data transfer jobs instead."
- New `JobScheduler#getPendingJobReasonsHistory`; new stop reason `STOP_REASON_TIMEOUT_ABANDONED`; `setImportantWhileForeground` is ignored.
- adb overrides: `OVERRIDE_QUOTA_ENFORCEMENT_TO_TOP_STARTED_JOBS` and `OVERRIDE_QUOTA_ENFORCEMENT_TO_FGS_JOBS`.
- [Android 16 behavior changes (all apps)](https://developer.android.com/about/versions/16/behavior-changes-all)

**Android 17 (API 37)**
- No documented job or FGS quota change. The changes are new `JobDebugInfo` APIs, and background-audio hardening (audio needs a visible activity or a non-shortService FGS).
- Self-broadcasts no longer raise process priority.
- Target >= 37: new `ACCESS_LOCAL_NETWORK` runtime permission (NEARBY_DEVICES group) required to "discover and connect to devices on the local area network". This was opt-in on Android 16. Users who already granted other NEARBY_DEVICES permissions aren't prompted again.
- Target >= 37: BAL hardening extended to `IntentSender`.
- [Android 17 summary](https://developer.android.com/about/versions/17/summary); [Android 17 behavior changes (target 37)](https://developer.android.com/about/versions/17/behavior-changes-17)

### Inferences
- **(a) Serving a file to a peer after a push**: start an FGS typed `connectedDevice` (declare `CHANGE_NETWORK_STATE` or `CHANGE_WIFI_MULTICAST_STATE`, both normal permissions, to satisfy the prerequisite) or `dataSync`.
  - connectedDevice avoids the 6h/24h cap and is the type Google documents for LAN device-to-device transfer.
  - dataSync is simpler and the cap is irrelevant for short transfers; implement `onTimeout(int,int)` on API 35+ anyway.
  - Declaring both (`connectedDevice|dataSync`) and passing the right type per use is allowed.
  - Over the Internet or relay (not LAN), dataSync is the more literal fit.
- **(b) User-initiated download**: on API 34+, schedule a UIDT job while the UI is visible. On 29-33, use a WorkManager long-running worker (`setForeground` with a dataSync type) started from the UI.
- **(c) Auto-pull**: expedited WorkManager with `RUN_AS_NON_EXPEDITED_WORK_REQUEST`. It is quota-bound per section 4. If the app is "Unrestricted", an FGS (dataSync) started directly from the push is allowed and not quota-bound, apart from the 6h/24h cap on target >= 35.
- **targetSdk 37 later**: the P2P LAN serving path will need the `ACCESS_LOCAL_NETWORK` runtime grant. Request it while the UI is visible, because it cannot be requested from the background.
- minSdk 29 note: `android:foregroundServiceType` exists since API 29. On devices 29-33 the type permissions aren't enforced, but declaring them is harmless.

### Gaps
- Didn't fetch the "Alternatives to data sync foreground services" page or any formal dataSync deprecation notice. Treat "dataSync discouraged" as an inference from its absence in Google's decision table.
- The local network permission page (scope: inbound server sockets vs outbound, mDNS) wasn't fetched. Need [local-network-permission](https://developer.android.com/privacy-and-security/local-network-permission) to confirm whether accepting inbound connections is covered.

---

## 4. WorkManager expedited quotas, App Standby buckets, Doze network restrictions, and what REQUEST_IGNORE_BATTERY_OPTIMIZATIONS changes for a sideloaded app

### Takeaway
Bucket quotas are severe for a rarely opened file-sharing app:
- Rare and Restricted buckets have **network disabled** for jobs.
- Expedited jobs get 5-30 minutes per 24h depending on bucket.
- Android 13+ moves an app into Restricted after 8 days without interaction.

Battery-optimization exemption ("Unrestricted") does three things:
- puts the app on the Doze exemption list, so it can use the network and partial wakelocks in Doze;
- exempts it from App Standby bucket restrictions;
- is an FGS-start exemption.

For a sideloaded app, Google Play's policy against requesting it doesn't apply, and P2P/task-automation is arguably an acceptable use case anyway.

### Cited Findings
- Bucket limits (approximate, "subject to change"):

| Bucket | Regular jobs | Expedited jobs | Alarms | Network |
|---|---|---|---|---|
| Active | 20 min / 60 min | 30 min / 24h | no limit | unrestricted |
| Working set | 10 min / 4h | 15 min / 24h | 10 per hour | unrestricted |
| Frequent | 10 min / 12h | 10 min / 24h | 2 per hour | unrestricted |
| Rare | 10 min / 24h | 10 min / 24h | 1 per hour | **disabled** |
| Restricted | once per day, 10 min | 5 min / 24h | 1 per day | **disabled** |

  Before Android 16, Active had no job limit. Since Android 13, the bucket no longer determines high-priority FCM quotas. — [Power management resource limits](https://developer.android.com/topic/performance/power/power-details)
- App-state overrides:
  - Visible or foreground app: no job limits, no network restriction.
  - **App running an FGS: network "No restrictions"**, but jobs are still bucket-limited (on Android 16+).
  - User "unrestricts" app battery: jobs get a "generous" limit, alarms are unlimited, network is "Unrestricted unless device is in data saver mode".
  - User restricts app battery: execution is restricted.
  - [Power management resource limits](https://developer.android.com/topic/performance/power/power-details)
- Device state:
  - Charging: no limits except for the Restricted bucket.
  - Screen off with Doze active: jobs are deferred to maintenance windows, network is "Restricted during doze", and FCM high priority has no limits.
  - [Power management resource limits](https://developer.android.com/topic/performance/power/power-details)
- Restricted bucket (device >= 12):
  - On Android 13+ an app enters it after **8 days** without user interaction (45 days on 12/12L), or after excessive broadcasts or bindings.
  - Jobs run once per day in a 10-minute batched session, there is 1 alarm per day, and the limits apply even when charging.
  - Exempt: companion-device apps, VPN apps, apps with active widgets, `USE_EXACT_ALARM` or `ACCESS_BACKGROUND_LOCATION` holders, and apps "the user has explicitly designated to provide 'unrestricted' functionality".
  - "Apps that are on the Doze exemption list are exempted from the App Standby Bucket-based restrictions."
  - Interactions that promote an app to Active: launching an activity, running a long-running FGS, the user tapping a notification. Swiping a notification away doesn't count.
  - [App Standby Buckets](https://developer.android.com/topic/performance/appstandby)
- Doze:
  - Suspends network, ignores wakelocks, defers alarms, jobs and syncs to maintenance windows (which become less frequent over time).
  - JobScheduler, and therefore WorkManager, doesn't run in Doze.
  - Partially exempt apps "can use the network and hold partial wake locks during Doze and App Standby", but their jobs and regular alarms are still deferred.
  - Users set this in Settings > Battery > Battery Optimization, via `ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS` or via a direct `ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` prompt for acceptable use cases.
  - "Google Play policies prohibit apps from requesting direct exemption ... unless the core function of the app is adversely affected."
  - Acceptable cases include messaging apps that "can't use FCM because of technical dependency on another messaging service" and task-automation apps.
  - Idle apps in App Standby get network about once a day.
  - [Doze and App Standby](https://developer.android.com/training/monitoring-device-state/doze-standby)

### Inferences
- A sideloaded app isn't bound by Play policy and can show the `ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` dialog (needs the `REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` manifest permission). Its use case (no FCM, self-hosted push) also matches Google's "can't use FCM" acceptable case.
- Granting it unlocks three independent things:
  - the FGS-start exemption (section 2),
  - Doze network and wakelock access,
  - escape from bucket quotas, including Rare/Restricted network blackout and the 8-day Restricted demotion.
- Without it, a rarely opened app could drift into Rare or Restricted, where push-triggered expedited jobs have no network. That would make auto-pull and serving fail silently, unless an FGS is obtained (FGS state has unrestricted network).
- Even without the exemption, once an FGS is running the process has network ("App process is running a foreground service: Network No restrictions"). So the hard part is *getting* the FGS started, not network access after that.

### Gaps
- No official numbers on Doze maintenance-window frequency or length (Android docs say only "less frequently over time").
- Unclear how OEM "Unrestricted/Optimized/Restricted" three-state battery UIs (Android 12+ settings) map to `isIgnoringBatteryOptimizations` on every OEM. On AOSP, "Unrestricted" corresponds to the allowlist (inferred, not sourced).

---

## 5. OEM battery killers (dontkillmyapp.com) and the impact on the ntfy distributor

### Takeaway
dontkillmyapp.com ranks Huawei, Xiaomi, OnePlus and Samsung worst (5/5), followed by Meizu, Asus, Ulefone/RugOne and Oppo (4/5). AOSP/Pixel, Nokia and HTC score 0. These OEM killers affect *both* ntfy (whose persistent FGS connection is the whole delivery path) and your app. Users must exempt both apps.

### Cited Findings
- Ranking, worst first:
  - 5 points: Huawei (exception: Nexus 6P), Xiaomi (exception: Android One), OnePlus, Samsung ("especially after the Android P update").
  - 4 points: Meizu, Asus, Ulefone and RugOne, Oppo.
  - 3 points: Wiko, Lenovo, Vivo, realme, Motorola, Blackview, Tecno.
  - 2 points: Sony, Unihertz.
  - 0 points: AOSP (Android One/Pixel/Nexus), Nokia, HTC.
  - The site offers a DontKillMyApp benchmark app and an IssueTracker template, and cites a CTS-D effort against app killing.
  - [dontkillmyapp.com](https://dontkillmyapp.com/)
- ntfy without instant delivery can delay messages by "many minutes, or even hours". Instant delivery depends on the ntfy FGS staying alive. — [ntfy docs: Phone](https://docs.ntfy.sh/subscribe/phone/)

### Inferences
- If an OEM kills the ntfy FGS, pushes stop entirely until ntfy restarts. So user guidance must cover the distributor first, then the app. Typical OEM steps (per-OEM pages on dontkillmyapp.com, not fetched here) include:
  - set battery to Unrestricted or "No restrictions",
  - enable Autostart (Xiaomi, Huawei, Oppo, Vivo),
  - lock the app in Recents,
  - remove it from Samsung's "Sleeping/Deep sleeping apps".
- A good in-app onboarding would:
  - detect the OEM via `Build.MANUFACTURER`,
  - check `isIgnoringBatteryOptimizations` for both its own package and the distributor,
  - deep-link to the per-OEM dontkillmyapp page.

### Gaps
- Per-OEM step lists (Samsung, Xiaomi/HyperOS, OnePlus/ColorOS, Huawei) weren't fetched in this session. The specific settings above come from general knowledge and should be verified on each dontkillmyapp.com/{oem} page.
- No source found that specifically measures ntfy reliability on these OEMs.

---

## 6. Network access from the background after a push wake (Doze maintenance windows, restricted bucket)

### Takeaway
After a UnifiedPush wake, your app's process isn't automatically network-enabled in Doze. Unlike FCM high priority, nothing official grants it temporary network access unless the distributor is a privileged system app using the temporary allowlist. Network becomes available once the app:
- holds an FGS ("No restrictions"), or
- is on the battery-optimization allowlist, or
- runs during a Doze maintenance window.

Jobs in Rare or Restricted buckets have network disabled.

### Cited Findings
- Doze "Suspends network access". Network is available during maintenance windows, and at full speed when the user wakes the device or plugs in a charger. — [Doze and App Standby](https://developer.android.com/training/monitoring-device-state/doze-standby)
- FCM wakes apps in Doze and "gives the app temporary access to network services and partial wakelocks". This is the platform mechanism UnifiedPush can only reproduce with privileged APIs (`setTemporaryAppAllowlist` / `PowerExemptionManager.addToTemporaryAllowList`), which are reserved for system distributors. — [Doze and App Standby](https://developer.android.com/training/monitoring-device-state/doze-standby); [UnifiedPush Android spec](https://unifiedpush.org/developers/spec/android/)
- App running an FGS: network unrestricted. Allowlisted ("unrestricted") apps: network unrestricted unless Data Saver is on. Rare and Restricted buckets: network disabled. — [Power management resource limits](https://developer.android.com/topic/performance/power/power-details)
- Doze-exempt apps "can use the network and hold partial wake locks during Doze and App Standby". — [Doze and App Standby](https://developer.android.com/training/monitoring-device-state/doze-standby)
- Target >= 37: LAN access additionally requires the `ACCESS_LOCAL_NETWORK` runtime permission. — [Android 17 behavior changes](https://developer.android.com/about/versions/17/behavior-changes-17)

### Inferences / Recommended approach (synthesis)
1. **Onboarding (UI visible)**:
   - Pick or install a distributor (ntfy pointed at the self-hosted server) and register with VAPID.
   - Request `POST_NOTIFICATIONS` (device >= 13).
   - Show the `ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` dialog for this app, and guide the user to do the same for ntfy, plus the OEM-specific steps.
   - Plan for `ACCESS_LOCAL_NETWORK` when moving to target 37.
2. **Manifest**:
   - `FOREGROUND_SERVICE`;
   - `FOREGROUND_SERVICE_CONNECTED_DEVICE` and/or `FOREGROUND_SERVICE_DATA_SYNC`;
   - `CHANGE_NETWORK_STATE` (connectedDevice prerequisite);
   - `REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`;
   - `RUN_USER_INITIATED_JOBS`;
   - `WAKE_LOCK`;
   - an exported service for `org.unifiedpush.android.connector.RAISE_TO_FOREGROUND` (connector 3.x should provide it; verify);
   - a `PushService` subclass.
3. **On push (`PushService.onMessage`)**: immediately call `startForegroundService()` for a TransferService typed `connectedDevice` (LAN) or `dataSync` (Internet/relay), wrapped in try/catch for `ForegroundServiceStartNotAllowedException`. It will succeed if:
   - the device is 10/11, or
   - the app is battery-unrestricted, or
   - the distributor's 5-second raise-to-foreground binding is active.
   Inside the FGS, network is unrestricted even in Doze. Hold a partial wakelock and a Wi-Fi lock for the transfer duration, then `stopSelf()`. Implement `onTimeout(int,int)` for API 35+.
4. **Fallback if the FGS start is denied**:
   - Enqueue expedited WorkManager with `RUN_AS_NON_EXPEDITED_WORK_REQUEST`. It is quota-bound, deferred in Doze, and has no network in Rare/Restricted.
   - Post a high-importance notification ("Peer X requests file Y - tap to share"). A tap is an FGS-start exemption and promotes the app to Active.
5. **User-initiated download**: UIDT on API 34+, and a WorkManager FGS worker on 29-33.
6. **Auto-pull**: expedited WorkManager, or a direct FGS if the app is unrestricted. On Android 16+, remember that jobs running alongside an FGS now count against the quota.

### Gaps
- No public measurement of how long after a UnifiedPush broadcast a non-allowlisted app in deep Doze can actually open a socket without an FGS.
- The interplay between the distributor's binding and Doze network access (whether binding at foreground importance also lifts the Doze network firewall for the bound app) is undocumented. Test with `adb shell dumpsys deviceidle force-idle` and `am set-standby-bucket <pkg> rare|restricted`.
