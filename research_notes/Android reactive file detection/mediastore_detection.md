# Reactive, battery-efficient detection of new media and download files on Android 10–16 (API 29–36)

Scope: a sideloaded app (minSdk 29), detecting new and changed items in MediaStore Images and Video (camera photos, screenshots, screen recordings) and in Downloads, for a background "recent files" indexer, without MANAGE_EXTERNAL_STORAGE. Research date: 2026-12-12. Primary sources: developer.android.com reference pages and guides, and AOSP `main` source pulled from android.googlesource.com: JobScheduler `ContentObserverController.java`, `JobStatus.java` and `JobServiceContext.java`; MediaProvider `MediaProvider.java`, `DatabaseHelper.java` and `AccessChecker.java`; androidx WorkManager `SystemJobInfoConverter.java`, `WorkRequest.kt` and `WorkerParameters.java`.

AOSP source URLs used, all on refs/heads/main or androidx-main:
- ContentObserverController: https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/apex/jobscheduler/service/java/com/android/server/job/controllers/ContentObserverController.java
- JobStatus: https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/apex/jobscheduler/service/java/com/android/server/job/controllers/JobStatus.java
- JobServiceContext: https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/apex/jobscheduler/service/java/com/android/server/job/JobServiceContext.java
- MediaProvider: https://android.googlesource.com/platform/packages/providers/MediaProvider/+/refs/heads/main/src/com/android/providers/media/MediaProvider.java
- DatabaseHelper: https://android.googlesource.com/platform/packages/providers/MediaProvider/+/refs/heads/main/src/com/android/providers/media/DatabaseHelper.java
- AccessChecker: https://android.googlesource.com/platform/packages/providers/MediaProvider/+/refs/heads/main/src/com/android/providers/media/AccessChecker.java
- WorkManager SystemJobInfoConverter: https://android.googlesource.com/platform/frameworks/support/+/refs/heads/androidx-main/work/work-runtime/src/main/java/androidx/work/impl/background/systemjob/SystemJobInfoConverter.java
- WorkManager WorkRequest.kt, WorkerParameters.java, AndroidManifest.xml: https://android.googlesource.com/platform/frameworks/support/+/refs/heads/androidx-main/work/work-runtime/src/main/

---

## Q1. JobScheduler content-URI triggers (addTriggerContentUri, setTriggerContentUpdateDelay/MaxDelay) and WorkManager addContentUriTrigger

### Takeaway
A content-trigger job is the only process-independent, push-style mechanism. The system (system_server) holds the ContentObserver, so your process does not need to be alive. You must re-schedule the job after every run, because trigger jobs cannot be periodic. Default batching is 10 s after the last change, and at most 2 min after the first change. Execution is still gated by Doze (deferred to maintenance windows) and by App Standby bucket runtime quotas. The Android 16 quota changes apply to these jobs too. On Android ≤16 the job does not survive a reboot (it cannot be persisted), so re-schedule on BOOT_COMPLETED. WorkManager does this for you. Treat `getTriggeredContentUris()` as a hint only. Always follow it with a generation-based MediaStore query.

### Cited Findings
**Semantics and re-scheduling**
- `addTriggerContentUri` "Add[s] a new content: URI that will be monitored with a ContentObserver, and will cause the job to execute if changed. If you have any trigger content URIs associated with a job, it will not execute until there has been a change report for one or more of them." — [JobInfo.Builder reference](https://developer.android.com/reference/android/app/job/JobInfo.Builder)
- Trigger URIs "can not be used in combination with setPeriodic(long). To continually monitor for content changes, you need to schedule a new JobInfo using the same job ID and observing the same URIs in place of calling JobService.jobFinished()". Call `schedule()` only after you have finished processing. Scheduling "before or during processing will cause the current job to be stopped … the wakelock will be released … and your app process may be killed". If you follow this pattern, "the system will continue monitoring for content changes, and propagate any changes it sees over to the next job you schedule, so you do not have to worry about missing new changes." — [JobInfo.Builder reference](https://developer.android.com/reference/android/app/job/JobInfo.Builder)
- AOSP confirms the hand-off. When a job is rescheduled with the same ID, `ContentObserverController.maybeStartTrackingJobLocked` re-records any previously reported changed authorities and URIs into the new instance ("If we have previously reported changed authorities/uris, then we failed to complete the job with them so will re-record them to report again"). `unprepareFromExecutionLocked` merges URIs back if the job did not complete. — [AOSP ContentObserverController.java](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/apex/jobscheduler/service/java/com/android/server/job/controllers/ContentObserverController.java)
- `TriggerContentUri.FLAG_NOTIFY_FOR_DESCENDANTS` maps to `registerContentObserver(uri, notifyForDescendants=true, …)` in system_server. — [AOSP ContentObserverController.java](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/apex/jobscheduler/service/java/com/android/server/job/controllers/ContentObserverController.java)

**Latency and delay defaults**
- `setTriggerContentUpdateDelay`: "the delay … from when a content change is detected until the job is scheduled. If there are more changes during that time, the delay will be reset to start at the time of the most recent change." `setTriggerContentMaxDelay`: "the maximum total delay … allowed from the first time a content change is detected until the job is scheduled." — [JobInfo.Builder reference](https://developer.android.com/reference/android/app/job/JobInfo.Builder)
- AOSP defaults and floors: `DEFAULT_TRIGGER_UPDATE_DELAY = 10*1000` ms, `MIN_TRIGGER_UPDATE_DELAY = 500` ms, `DEFAULT_TRIGGER_MAX_DELAY = 2*60*1000` ms, `MIN_TRIGGER_MAX_DELAY = 1000` ms. A negative value (unset) gives the default, and a smaller value is clamped to the minimum. — [AOSP JobStatus.java](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/apex/jobscheduler/service/java/com/android/server/job/controllers/JobStatus.java)
- AOSP: when the accumulated changed-URI set reaches `URIS_URGENT_THRESHOLD = 40`, the controller triggers immediately ("If we start getting near the limit, GO NOW!"), ignoring the update delay. — [AOSP ContentObserverController.java](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/apex/jobscheduler/service/java/com/android/server/job/controllers/ContentObserverController.java)
- Satisfying the content trigger only makes the job *eligible*. Readiness also requires the implicit constraints `mReadyNotDozing && mReadyNotRestrictedInBg`, plus quota. — [AOSP JobStatus.java](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/apex/jobscheduler/service/java/com/android/server/job/controllers/JobStatus.java)

**getTriggeredContentUris / getTriggeredContentAuthorities**
- `getTriggeredContentUris()` "will be null if either no URIs have triggered it (it went off due to a deadline or other reason), the number of changed URIs is too large to report, or a persisted job was triggered prior to a device reboot". "You can always use getTriggeredContentAuthorities() to determine whether the job was triggered due to any content changes." — [JobParameters reference](https://developer.android.com/reference/android/app/job/JobParameters)
- AOSP `main`: `MAX_URIS_REPORTED = 50`. In `onChange`, a URI is added only `if (inst.mChangedUris.size() < MAX_URIS_REPORTED)`, but the authority is always recorded. `JobServiceContext` then passes `changedUris.toArray()` if non-null. In current AOSP the URI list therefore appears to be truncated at 50 rather than nulled, which differs from the doc wording. — [AOSP ContentObserverController.java](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/apex/jobscheduler/service/java/com/android/server/job/controllers/ContentObserverController.java); [AOSP JobServiceContext.java](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/apex/jobscheduler/service/java/com/android/server/job/JobServiceContext.java)
- For each MediaStore change, MediaProvider notifies several URIs: the per-item collection URI (e.g. `content://media/<vol>/images/media/<id>`), the generic `Files` URI for the same id, the `Downloads` URI if `is_download`, and then all of these again for the synthetic `external` volume. A single photo therefore produces about 4 URIs, and the 50-URI cap or 40-URI urgent threshold is reached after roughly 10–12 items. — [AOSP MediaProvider.java `acceptWithExpansion`](https://android.googlesource.com/platform/packages/providers/MediaProvider/+/refs/heads/main/src/com/android/providers/media/MediaProvider.java)

**Reboot / persistence**
- `setPersisted`: "Persisting jobs with trigger content URIs is not supported on all Android releases. On releases without this support, including all earlier releases, persisting a job that uses addTriggerContentUri will throw an IllegalArgumentException when build() is called." On releases that support it, the limits are: at most 32 distinct trigger URIs per persisted job, each URI ≤1,000 chars, combined ≤4,096 chars, and a non-empty authority is required. After a reboot, `getTriggeredContentUris()` is null and `getTriggeredContentAuthorities()` reports all configured authorities. — [JobInfo.Builder reference](https://developer.android.com/reference/android/app/job/JobInfo.Builder)
- The current JobParameters docs reference a "version of Android following CINNAMON_BUN" for new stop reasons. This indicates the reference docs now describe post-Android-16 platform work, so persisted trigger jobs are a newer-than-16 capability. — [JobParameters reference](https://developer.android.com/reference/android/app/job/JobParameters)

**Doze, App Standby buckets and quotas**
- Device state: "Screen off and doze is active: Execution limits are enforced based on the standby bucket, and execution is deferred to doze maintenance window". Charging: "No execution limits except for restricted standby bucket". — [Power management resource limits](https://developer.android.com/topic/performance/power/power-details)
- Regular-job quota per bucket: Active "up to 20 minutes in a rolling 60 minute period" (enforced only from Android 16; previously unlimited). Working set: 10 min per 4 h. Frequent: 10 min per 12 h. Rare: 10 min per 24 h. Restricted: "Once per day for up to 10 minutes". Expedited quotas are 30, 15, 10, 10 and 5 min per 24 h respectively. "WorkManager uses JobScheduler … workers are thus impacted by job resource limits." "The values are also subject to change." — [Power management resource limits](https://developer.android.com/topic/performance/power/power-details)
- Before Android 16 there was no execution limit when the app was running a foreground service or when the user had unrestricted its battery. From Android 16, quota is enforced in both cases ("Execution limit is generous" for unrestricted). If the user manually restricts battery, "Execution is restricted". — [Power management resource limits](https://developer.android.com/topic/performance/power/power-details)
- **Android 16 (all apps):** "active standby buckets will start being enforced by a generous runtime quota". Jobs started while the app is in the top state that continue after it becomes invisible "will adhere to the job runtime quota". Jobs running concurrently with an FGS "will adhere to the job runtime quota". This "impacts tasks scheduled using WorkManager, JobScheduler, and DownloadManager". The new `JobScheduler#getPendingJobReasonsHistory` API helps diagnose. — [Android 16 behavior changes (all apps)](https://developer.android.com/about/versions/16/behavior-changes-all)
- **Android 16:** new stop reason `STOP_REASON_TIMEOUT_ABANDONED` for jobs whose `JobParameters` was garbage-collected without `jobFinished`. "If there are frequent occurrences … the system will take mitigation steps to reduce job frequency." WorkManager users are not affected. `setImportantWhileForeground` is ignored. — [Android 16 behavior changes (all apps)](https://developer.android.com/about/versions/16/behavior-changes-all); [JobParameters reference](https://developer.android.com/reference/android/app/job/JobParameters)
- **Android 15 (VANILLA_ICE_CREAM):** `build()` throws for negative deadlines or latencies and for "jobs with extremely short time windows". This is relevant only if you combine a trigger with `setOverrideDeadline`. — [JobInfo.Builder reference](https://developer.android.com/reference/android/app/job/JobInfo.Builder)
- `STOP_REASON_APP_STANDBY` ("The current standby bucket requires that the job stop now", see `STANDBY_BUCKET_RESTRICTED`), `STOP_REASON_QUOTA`, `STOP_REASON_DEVICE_STATE` (Doze, battery saver) and `STOP_REASON_USER` ("force-stop, adb shell commands, uninstalling") exist. — [JobParameters reference](https://developer.android.com/reference/android/app/job/JobParameters)

**WorkManager Constraints.Builder.addContentUriTrigger**
- WorkManager maps each `ContentUriTrigger` directly onto `JobInfo.Builder.addTriggerContentUri` (descendants maps to `FLAG_NOTIFY_FOR_DESCENDANTS`). It also maps `contentTriggerUpdateDelay` and `MaxDelay`. It sets `setPersisted(mIsJobSchedulerPersistenceEnabled && !constraints.hasContentUriTriggers())`, so content-trigger work is never a persisted JobScheduler job. — [AOSP androidx SystemJobInfoConverter.java](https://android.googlesource.com/platform/frameworks/support/+/refs/heads/androidx-main/work/work-runtime/src/main/java/androidx/work/impl/background/systemjob/SystemJobInfoConverter.java)
- WorkManager declares `RescheduleReceiver` for `BOOT_COMPLETED`. It is disabled by default and enabled at runtime when work exists. This is how WorkManager re-creates non-persisted JobScheduler jobs, including content-trigger ones, after a reboot. — [androidx work-runtime AndroidManifest.xml](https://android.googlesource.com/platform/frameworks/support/+/refs/heads/androidx-main/work/work-runtime/src/main/AndroidManifest.xml)
- Expedited work cannot have content-URI triggers. `WorkRequest.Builder.build()` treats `hasContentUriTriggers()` as unsupported and fails with "Expedited jobs only support network and storage constraints". — [AOSP androidx WorkRequest.kt](https://android.googlesource.com/platform/frameworks/support/+/refs/heads/androidx-main/work/work-runtime/src/main/java/androidx/work/WorkRequest.kt)
- `WorkerParameters.getTriggeredContentUris()` and `getTriggeredContentAuthorities()` mirror JobParameters. They default to empty lists, not null. — [AOSP androidx WorkerParameters.java](https://android.googlesource.com/platform/frameworks/support/+/refs/heads/androidx-main/work/work-runtime/src/main/java/androidx/work/WorkerParameters.java)

### Inferences
- Typical latency, foreground or awake device: about update-delay plus scheduling slack, so roughly 0.5–10 s if you set a small update delay. During a camera burst, the 40-URI urgent threshold (about 10 photos × 4 URIs) fires the job early. Screen-off in Doze: latency extends to the next maintenance window, which can be minutes to hours. Restricted bucket: effectively about once per day. A sideloaded app the user opens regularly will usually sit in Active or Working set.
- Recommended trigger URIs: `MediaStore.Images.Media.getContentUri("external")` and `MediaStore.Video.Media.getContentUri("external")` with descendants=true. Alternatively use one `MediaStore.Files.getContentUri("external")` with descendants, which also covers Downloads notifications. Because MediaProvider also notifies the `external` alias, observing `external` catches changes on every volume, SD cards included.
- Write the JobService so that it (1) ignores the triggered URI list except as a "something changed" signal, (2) runs a `GENERATION_MODIFIED > lastGen` query, then (3) calls `schedule()` with the same job ID as its last action. That pattern is loss-free across truncation, reboots (re-schedule on BOOT_COMPLETED and on app start) and process death.
- A user force-stop cancels all jobs (STOP_REASON_USER), and they stay gone until the app is next launched. Re-arm at every `Application.onCreate`.
- In WorkManager, use a unique `OneTimeWorkRequest` with `ExistingWorkPolicy.APPEND_OR_REPLACE` or `REPLACE`, re-enqueued at the end of `doWork()`.

### Gaps
- No official, measured latency distribution for content-trigger jobs was found. The numbers above derive from AOSP defaults plus the Doze and bucket docs.
- The docs' "null when too many URIs" versus the AOSP 50-entry truncation was not checked across older release branches (android-10 to android-16). Older trees may have nulled the list. Code defensively for both.
- Which exact Android release first allows `setPersisted(true)` with trigger URIs was not confirmed. The reference docs say only "not supported on all Android releases".
- Whether `PeriodicWorkRequest` combined with `addContentUriTrigger` is rejected or silently behaves oddly was not confirmed from source. Use OneTimeWork.

---

## Q2. ContentObserver on MediaStore (in-process)

### Takeaway
A plain `ContentResolver.registerContentObserver` gives near-instant callbacks (MediaProvider batches notifications per transaction), but only while your process is alive. If the process dies, the registration is gone. On API 30+ you get `NOTIFY_INSERT`, `NOTIFY_UPDATE` and `NOTIFY_DELETE` flags plus a batched `Collection<Uri>` overload. Callbacks are cheap. The cost is that your process has to stay alive, which on a modern device means a foreground service. Use it for UI freshness while the app is visible, not as the background mechanism.

### Cited Findings
- Overloads: `onChange(boolean)`, `onChange(boolean, Uri)`, `onChange(boolean, Uri, int flags)` and `onChange(boolean, Collection<Uri>, int flags)`. The flags are "either 0 or a combination of NOTIFY_SYNC_TO_NETWORK, NOTIFY_SKIP_NOTIFY_FOR_DESCENDANTS, NOTIFY_INSERT, NOTIFY_UPDATE, NOTIFY_DELETE". "To ensure correct operation on older versions of the framework that did not provide richer arguments, applications should implement all overloads." — [ContentObserver reference](https://developer.android.com/reference/android/database/ContentObserver)
- MediaProvider emits typed notifications through `notifyInsert`, `notifyUpdate` and `notifyDelete`, which call `notifyChange(uri, ContentResolver.NOTIFY_INSERT|UPDATE|DELETE)`. `NOTIFY_SYNC_TO_NETWORK` is always OR-ed in. Inside a DB transaction, URIs are collected per flag set and dispatched on commit as `notifyChange(Collection<Uri>, null, flags)` in partitions of `NOTIFY_BATCH_SIZE = 256`. — [AOSP DatabaseHelper.java](https://android.googlesource.com/platform/packages/providers/MediaProvider/+/refs/heads/main/src/com/android/providers/media/DatabaseHelper.java)
- The expanded notification URIs for inserts, updates and deletes are the per-type item URI, the `Files` item URI, the `Downloads` item URI (only when `isDownload`), and the same three for the `external` volume. Audio inserts additionally notify the Genres, Playlists, Artists and Albums collection URIs. — [AOSP MediaProvider.java `acceptWithExpansion`](https://android.googlesource.com/platform/packages/providers/MediaProvider/+/refs/heads/main/src/com/android/providers/media/MediaProvider.java)
- The media guide recommends periodically checking MediaStore for updates whenever data is cached, i.e. don't rely on observers alone. — [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media)

### Inferences
- With an observer you see the URI of a pending item when it is inserted (IS_PENDING=1). Opening it fails for non-owners (see Q4), and the later `NOTIFY_UPDATE` when IS_PENDING goes to 0 is the real "file ready" event. A delete gives `NOTIFY_DELETE` with an id you can no longer query.
- Keeping a process alive only for an observer requires a foreground service. On Android 14+ that needs a typed FGS (`dataSync` has a 6 h/day cap on Android 15+; `specialUse` would suit a sideloaded app), plus a persistent notification. This is outside this note's sources and should be verified by the FGS researcher.
- Hybrid recommended: an in-process observer while the app is foreground, plus a content-trigger job for the background. Both feed the same generation-based delta query.

### Gaps
- I did not verify whether ContentService filters observer callbacks by the observer's read permission. That would matter for whether a partial-access app is even notified of items it cannot see.
- I found no official statement on the battery cost of a registered observer. Delivery is binder IPC per batch, so cost scales with change rate, not with time.

---

## Q3. FileObserver / inotify under scoped storage

### Takeaway
FileObserver (inotify) still exists and works on paths your app can read. Under scoped storage with READ_EXTERNAL_STORAGE or READ_MEDIA_* that includes media in shared directories (DCIM, Pictures, Movies, and media inside Download). Independent research on an Android 12 emulator shows inotify on shared storage can observe other apps' accesses to shared *media* files. Even so, it needs a live process, gives raw filesystem events (partial writes, temp names, `.pending-…` files), needs one watch per directory (non-recursive), and has developer reports of breakage at targetSdk 30. It also cannot see non-media files in Download/ that other apps own. Verdict: not worth it as the primary mechanism. MediaStore generations plus content triggers are strictly better.

### Cited Findings
- On Android 11+ apps can use `File` APIs and native `fopen()` on shared-storage media via direct paths. "If your app tries to access a file using the File API and it doesn't have the necessary permissions, a FileNotFoundException occurs." Random reads through FUSE "can be up to twice as slow". — [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media)
- "Android 11 or higher supports Filesystem in Userspace (FUSE), which enables the MediaProvider module to examine file operations in user space and to gate access to files based on the policy to allow, deny, or redact access." — [AOSP Scoped storage](https://source.android.com/docs/core/storage/scoped)
- Ruggia et al., "Android, Notify Me When It Is Time To Go Phishing" (EuroS&P 2023), used an Android 12.0 (API 31) emulator. On Android 10+, READ_EXTERNAL_STORAGE "only allows detecting those [apps] that access shared media files" via inotify. Before API 29 it allowed detecting access to any external-storage file. They also found that world-traversable `Android/data/<pkg>` paths allowed some inotify monitoring without permissions. They note "apps can watch file system events … through the standard inotify APIs, and Java/Kotlin, using the FileObserver class." — [Ruggia et al., EuroS&P'23 (PDF)](https://www.s3.eurecom.fr/docs/eurosp23_inotify.pdf)
- Developer report: a FileObserver watching a WhatsApp Images folder "stopped working" after moving targetSdk from 29 to 30, with no resolution in the thread. This is anecdotal. — [Stack Overflow 69793633 (mirror)](https://kiwix.lema.org/stackoverflow.com_en_all_2023-11/questions/69793633/fileobserver-not-working-on-android-sdk-30)
- Android 11 ignores `requestLegacyExternalStorage` once an app targets 30. — [Android 11 storage updates](https://developer.android.com/about/versions/11/privacy/storage)

### Inferences
- FileObserver events are only as visible as the files are. Non-media files in Download/ owned by other apps are hidden through FUSE without MANAGE_EXTERNAL_STORAGE, so inotify will not reliably report them.
- inotify requires a live process (same as ContentObserver), and the watch descriptors are lost when the process dies.
- On Android 12+ devices with FUSE passthrough, whether inotify on the FUSE path fires for writes by other apps may vary by kernel and OEM. The SO report suggests it can break.

### Gaps
- I found no official Google statement on FileObserver semantics over the FUSE mount (`/storage/emulated/0`), and no Issue Tracker thread confirming or denying cross-app event delivery on Android 11–16. Stack Overflow pages could not be fetched directly.

---

## Q4. MediaStore.getVersion / getGeneration, GENERATION_ADDED/MODIFIED, API 29 fallback, IS_PENDING, IS_TRASHED, RELATIVE_PATH

### Takeaway
On API 30+, store the pair `(MediaStore.getVersion(ctx, volume), lastGeneration)` for each volume. On each wake, if the version changed, do a full resync. Otherwise query `GENERATION_MODIFIED > lastGeneration`, which covers both new items and pending items being published, and advance to `getGeneration()`. On API 29 there are no generation columns. Fall back to `DATE_ADDED`/`DATE_MODIFIED` (in seconds) with an overlap window plus `_ID` de-duplication. By default pending and trashed rows are excluded from queries. Use RELATIVE_PATH (or BUCKET_DISPLAY_NAME) to classify Screenshots, Camera and Screen recordings.

### Cited Findings
- `getGeneration(Context, volumeName)`: "Return the latest generation value for the given volume. … Generation numbers are monotonically increasing over time, and can be safely arithmetically compared." It is more robust than DATE_ADDED/DATE_MODIFIED "since those values may change in unexpected ways when apps use File.setLastModified(long) or when the system clock is set incorrectly." "Before comparing … confirm that the overall version hasn't changed by checking MediaStore.getVersion(Context,String) … If the overall version changes, you should assume that generation numbers have been reset and perform a full synchronization pass." `volumeName` must come from `getExternalVolumeNames()`. The docs label it "Added in R Extensions 1". — [MediaStore reference](https://developer.android.com/reference/android/provider/MediaStore)
- `GENERATION_ADDED`: "Generation number at which metadata for this media item was first inserted." `GENERATION_MODIFIED`: "Generation number at which metadata for this media item was last changed." Both are read-only INTEGER columns. — [MediaStore.MediaColumns reference](https://developer.android.com/reference/android/provider/MediaStore.MediaColumns)
- Guide: `getVersion()` "is a unique string that changes whenever the media store changes substantially … Complete this check at app process startup time." "The media store version number doesn't change as a result of app-side changes, such as when an app adds a media file." For `getGeneration()`: "As long as the media store version doesn't change, the return value of this method monotonically increases over time." — [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media)
- Implementation: the generation is a single counter per database (`SELECT generation FROM local_metadata`), written into `generation_added` and `generation_modified`. There is an index `generation_modified_index ON files(generation_modified)`, so `generation_modified > ?` queries are indexed. A `deleted_media` table (id, old_id, generation_modified) tracks deletions internally. — [AOSP DatabaseHelper.java](https://android.googlesource.com/platform/packages/providers/MediaProvider/+/refs/heads/main/src/com/android/providers/media/DatabaseHelper.java)
- `DATE_ADDED` is seconds since epoch. `DATE_MODIFIED` is "Indexed value of File.lastModified()" in seconds. `DATE_TAKEN` is milliseconds, from EXIF DATETIME_ORIGINAL or METADATA_KEY_DATE. — [MediaStore.MediaColumns reference](https://developer.android.com/reference/android/provider/MediaStore.MediaColumns)
- `IS_PENDING`: "While this flag is set, only the owner of the item can open the underlying file; requests from other apps will be rejected." Pending items persist until set to 0 or expired via `DATE_EXPIRES` ("default pending expiration is typically 7 days, and the default trashed expiration is typically 30 days"). `IS_TRASHED`: "Trashed items are retained until they expire". — [MediaStore.MediaColumns reference](https://developer.android.com/reference/android/provider/MediaStore.MediaColumns)
- `QUERY_ARG_MATCH_PENDING` and `QUERY_ARG_MATCH_TRASHED` (values MATCH_DEFAULT, INCLUDE, EXCLUDE, ONLY): "By default, pending items are filtered away" and "By default, trashed items are filtered away from operations." — [MediaStore reference](https://developer.android.com/reference/android/provider/MediaStore)
- `RELATIVE_PATH`: for example `DCIM/Vacation/`. "This value should only be used for organizational purposes, and you should not attempt to construct or access a raw filesystem path using this value." `BUCKET_DISPLAY_NAME` is the auto-computed "primary bucket display name". `DATA` holds an absolute path that may be used for file operations, though "openFileDescriptor … is recommended for better performance". `VOLUME_NAME` is also available. — [MediaStore.MediaColumns reference](https://developer.android.com/reference/android/provider/MediaStore.MediaColumns)
- `OWNER_PACKAGE_NAME`: "From Android UPSIDE_DOWN_CAKE onwards, visibility and query of this field will depend on package visibility. For ContentResolver.query operation, result set will be restricted to visible packages only." AOSP adds that from U, using owner package name in query arguments restricts results to self-owned packages. — [MediaStore.MediaColumns reference](https://developer.android.com/reference/android/provider/MediaStore.MediaColumns); [AOSP MediaProvider.java](https://android.googlesource.com/platform/packages/providers/MediaProvider/+/refs/heads/main/src/com/android/providers/media/MediaProvider.java)
- `INFERRED_DATE` (R Extensions 15) is DATE_TAKEN if present, otherwise DATE_MODIFIED. — [MediaStore.MediaColumns reference](https://developer.android.com/reference/android/provider/MediaStore.MediaColumns)
- Collections: Images (DCIM/, Pictures/, "including photographs and screenshots"), Video (DCIM/, Movies/, Pictures/), Downloads (Download/, API 29+). Query `getContentUri(MediaStore.VOLUME_EXTERNAL)` to cover all volumes. — [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media)

### Inferences
- Delta query (API 30+): `Images.Media.getContentUri("external")` (and the Video equivalent) with selection `generation_modified > ?`, ordered by `generation_modified`. Keep the default pending/trashed exclusion so you only see ready items. Pending→published bumps `generation_modified`, so the item appears on the run where it becomes readable. Store the generation per volume (getGeneration is per volume) or use the max across `getExternalVolumeNames()`. Advance the cursor only after successful persistence.
- Use `GENERATION_ADDED > lastGen` instead if you only want "new" items and not edits or renames. Note that a rename or move (RELATIVE_PATH update) bumps `GENERATION_MODIFIED`.
- Deletes are not visible from a delta query. Reconcile periodically by checking that indexed `_ID`s still exist, or use the `NOTIFY_DELETE` URIs when available.
- API 29 fallback: `date_added >= (lastScanSec - 60)`, de-duplicated by `_ID` (and by `_ID > lastMaxId` as a secondary heuristic, since `_ID` is AUTOINCREMENT-like in practice). The observer and trigger-job signals stay the same, only the query differs.
- Classification by RELATIVE_PATH (OEM-dependent; check case-insensitively):
  - Camera: `DCIM/Camera/`
  - Screenshots: `Pictures/Screenshots/` (Pixel/AOSP) or `DCIM/Screenshots/` (Samsung, some others)
  - Screen recordings: e.g. `Movies/` on Pixel, `DCIM/Screen recordings/` on Samsung, `Movies/ScreenRecorder` or similar elsewhere
  - BUCKET_DISPLAY_NAME ("Camera", "Screenshots", "Screen recordings") is an easier first-level key.
  - These paths are from general knowledge, not verified against a source in this session.

### Gaps
- No official doc says whether `getVersion` changes after a MediaProvider mainline update, a data wipe or a DB rebuild. The docs say only "changes substantially". Treat any change as "full resync".
- I did not verify the exact screenshot and screen-recording directories per OEM.

---

## Q5. Permissions: READ_EXTERNAL_STORAGE (29–32), READ_MEDIA_IMAGES/VIDEO (33+), READ_MEDIA_VISUAL_USER_SELECTED (34+), ACCESS_MEDIA_LOCATION

### Takeaway
Declare `READ_EXTERNAL_STORAGE` with maxSdkVersion 32, plus `READ_MEDIA_IMAGES` and `READ_MEDIA_VIDEO`, plus `READ_MEDIA_VISUAL_USER_SELECTED` (so you control re-selection), plus `ACCESS_MEDIA_LOCATION`. A background indexer is only useful with full access. Under Android 14+ partial access ("Select photos and videos"), queries return only the user-granted items (the `media_grants` table), so newly captured photos are invisible and background detection effectively stops. Detect this state and prompt the user.

### Cited Findings
- Manifest pattern: `READ_EXTERNAL_STORAGE` maxSdkVersion="32", `READ_MEDIA_IMAGES`, `READ_MEDIA_VIDEO`, `READ_MEDIA_VISUAL_USER_SELECTED`. Runtime: on 34+ request all three together, on 33 request IMAGES and VIDEO, otherwise READ_EXTERNAL_STORAGE. Full access check: READ_MEDIA_IMAGES or READ_MEDIA_VIDEO granted. Partial: only READ_MEDIA_VISUAL_USER_SELECTED granted. — [Android 14 partial photo/video access](https://developer.android.com/about/versions/14/changes/partial-photo-video-access)
- The table of which apps get Selected Photos Access:

  | Target SDK | Declares READ_MEDIA_VISUAL_USER_SELECTED | Selected Photos Access | Behaviour |
  |---|---|---|---|
  | 33 | No | Disabled | — |
  | 33 | Yes | Enabled | app-controlled |
  | 34+ | No | Enabled | system compatibility mode |
  | 34+ | Yes | Enabled | app-controlled |

  In compatibility mode, choosing "Select photos" grants READ_MEDIA_IMAGES/VIDEO temporarily, and "When your app moves to the background … the system eventually denies these permissions." — [Android 14 partial photo/video access](https://developer.android.com/about/versions/14/changes/partial-photo-video-access)
- Partial access: "Your app's access to the selected photos and videos expires eventually." Don't cache or assume full access, and "Refresh the results when your app goes through onResume". From Android 15 (and Android 14 with a Play system update, extension version ≥12), `QUERY_ARG_LATEST_SELECTION_ONLY` is available. — [Android 14 partial photo/video access](https://developer.android.com/about/versions/14/changes/partial-photo-video-access); [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media)
- AOSP: with only USER_SELECTED, Images, Video, Downloads and Files queries get the where-clause `_id IN (SELECT file_id FROM media_grants WHERE …)`. Access is read-only. — [AOSP AccessChecker.java](https://android.googlesource.com/platform/packages/providers/MediaProvider/+/refs/heads/main/src/com/android/providers/media/AccessChecker.java)
- Upgrade path: apps that held READ_EXTERNAL_STORAGE or READ_MEDIA_* before a device upgrade to 14 keep full access, and READ_MEDIA_IMAGES/VIDEO are auto-granted. Permission can still be revoked by auto-reset or hibernation. — [Android 14 partial photo/video access](https://developer.android.com/about/versions/14/changes/partial-photo-video-access)
- ACCESS_MEDIA_LOCATION: for apps targeting 29+ that need "unredacted EXIF metadata from photos", declare it and request it at runtime. Then call `MediaStore.setRequireOriginal(uri)` before opening. Without it, an exception is thrown or location is redacted. "There is no guarantee that your app has access to unredacted EXIF metadata". The XMP column has location "redacted … for privacy reasons". — [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media); [MediaStore.MediaColumns reference](https://developer.android.com/reference/android/provider/MediaStore.MediaColumns)
- On Android 11+, READ_EXTERNAL_STORAGE appears in Settings as "Allowed for all files", but "this access to 'all files' is read-only". — [Android 11 storage updates](https://developer.android.com/about/versions/11/privacy/storage)
- Permission state can change after "permission reset, app hibernation, a user-initiated change". — [Android 14 partial photo/video access](https://developer.android.com/about/versions/14/changes/partial-photo-video-access)
- The Play policy restriction on READ_MEDIA_IMAGES/VIDEO is not relevant when sideloading. — [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media)

### Inferences
- In each background run, check `checkSelfPermission(READ_MEDIA_IMAGES/VIDEO)`. If only USER_SELECTED is granted, mark the indexer "degraded" and post a notification asking for full access. Generation deltas would otherwise silently return only previously granted items.
- Auto-revoke of unused-app permissions (Android 11+) and hibernation (Android 12+) can strip permissions from an app the user never opens. Ask the user to disable "Pause app activity if unused" (`Intent.ACTION_APPLICATION_DETAILS_SETTINGS` or `IntentCompat.createManageUnusedAppRestrictionsIntent`). This is general knowledge, not separately sourced here.

### Gaps
- I did not find whether new media captured after a partial grant is ever auto-added to `media_grants`. The AOSP where-clause and docs imply it is not.

---

## Q6. Downloads: can READ_MEDIA_* or READ_EXTERNAL_STORAGE see other apps' files in Download/? Verdict.

### Takeaway (verdict)
**No, not for non-media files.** Scoped-storage apps targeting 30+, on any Android 11–16 device, see the following.
- `MediaStore.Downloads` returns only rows your app owns, whatever read permissions you hold.
- `MediaStore.Files` returns your own rows plus rows whose `media_type` is image, video or audio (and subtitle or playlist) for which you hold the matching read permission. This applies in any directory, Download/ included.
- `MediaStore.Images` and `MediaStore.Video` also return images and videos located in Download/.
- PDFs, ZIPs, APKs and documents downloaded by other apps are **invisible** to MediaStore without MANAGE_EXTERNAL_STORAGE.
- SAF `ACTION_OPEN_DOCUMENT_TREE` cannot grant the `Download` directory itself on API 30+. It can grant a *subfolder* of Download/, and `ACTION_OPEN_DOCUMENT` can pick individual files.
- So the only no-MANAGE_EXTERNAL_STORAGE routes to other apps' non-media downloads are user-picked files, or a user-picked subfolder of Download/ (with a persisted tree grant you can poll with `DocumentsContract` queries).
- On an API 29 device only, `requestLegacyExternalStorage="true"` plus READ_EXTERNAL_STORAGE gives legacy full read, including `MediaStore.Downloads` and Files for all types.

### Cited Findings
- AOSP `AccessChecker.getWhereForConstrainedAccess`:
  - `DOWNLOADS`: "Allow access to owned files" (`owner_package_name` match), with an external-primary match added only for legacy *write*.
  - `FILES`: owned files, plus `media_type` audio/playlist/subtitle if the app has Audio access, video/subtitle if it has Video access, image if it has Images access, plus default-directory matching for the System Gallery role only.
  - Full Downloads/Files access is granted only when `callingIdentity.isCallingPackageLegacyRead()` ("Allow apps with legacy read access to read all files").
  
  — [AOSP AccessChecker.java](https://android.googlesource.com/platform/packages/providers/MediaProvider/+/refs/heads/main/src/com/android/providers/media/AccessChecker.java)
- "If your app wants to access a file within the MediaStore.Downloads collection that your app didn't create, you must use the Storage Access Framework." — [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media)
- "To access media files that other apps create, you must declare the appropriate storage-related permissions, and the files must reside in one of the following media collections: MediaStore.Images, MediaStore.Video, MediaStore.Audio. As long as a file is viewable from [those] queries, it's also viewable using the MediaStore.Files query." With scoped storage, `MediaStore.Files` "shows only the photos, videos, and audio files that your app has created" unless the app holds read permissions. — [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media)
- "If your app works with documents and files that don't exclusively contain media content, such as files that use the EPUB or PDF file extension, use the ACTION_OPEN_DOCUMENT intent action". — [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media)
- On Android 11+ (for apps targeting 30+), `ACTION_OPEN_DOCUMENT_TREE` cannot request "The root directory of the internal storage volume", reliable SD-card roots, or "The Download directory". Individual files cannot be selected from `Android/data/` or `Android/obb/`. — [Android 11 storage updates](https://developer.android.com/about/versions/11/privacy/storage); [Access documents and other files](https://developer.android.com/training/data-storage/shared/documents-files)
- `takePersistableUriPermission` keeps access across restarts, but access is lost "if the associated document is moved or deleted". — [Access documents and other files](https://developer.android.com/training/data-storage/shared/documents-files)
- Apps contribute to `MediaStore.Downloads` without any permission. On a target of 30+, WRITE_EXTERNAL_STORAGE "no longer provide[s] any additional access". — [Android 11 storage updates](https://developer.android.com/about/versions/11/privacy/storage)
- Content-trigger and observer notifications for download items go to `content://media/<vol>/downloads/<id>` (and to `files/<id>`) when `is_download=1`. — [AOSP MediaProvider.java](https://android.googlesource.com/platform/packages/providers/MediaProvider/+/refs/heads/main/src/com/android/providers/media/MediaProvider.java)
- `IS_DOWNLOAD`: "Flag indicating if the media item has been marked as being part of the Downloads collection." — [MediaStore.MediaColumns reference](https://developer.android.com/reference/android/provider/MediaStore.MediaColumns)

### Inferences
- Practical design:
  - For media downloads (images, videos, and audio if READ_MEDIA_AUDIO is added), query `MediaStore.Files` (or Images/Video) with `relative_path LIKE 'Download/%'` and the generation delta. `is_download=1` can also be used as a column filter in Files queries.
  - For non-media downloads, either accept MANAGE_EXTERNAL_STORAGE, which is easy for a sideloaded app because it is a Settings toggle with no Play review, or ask the user to pick specific subfolders of Download/ via SAF.
  - Most browsers save directly to `Download/` root, so the SAF subfolder route misses typical downloads.
- A content-trigger job on `MediaStore.Files` / `Downloads` URIs still fires for other apps' non-media downloads, because notifications are not permission-filtered at the URI level (unverified, see Q2 gaps). The follow-up query will return nothing you can read, though, so the signal is useless without MANAGE_EXTERNAL_STORAGE.

### Gaps
- I did not test whether DownloadManager's own provider (`content://downloads/public_downloads`) exposes other apps' downloads. Historically it does not without privileged permissions.
- I did not verify whether SAF `OPEN_DOCUMENT_TREE` on a Download *subfolder* works on every OEM's DocumentsUI for Android 15/16.

---

## Q7. Reading the actual bytes later from a background worker (ContentResolver.openFileDescriptor)

### Takeaway
No background-specific restriction applies. If the app holds the read permission when the worker runs, `openFileDescriptor(uri, "r")` works from a job or worker exactly as in the foreground. Storage permissions are not "while-in-use". The failure modes are: IS_PENDING items (other apps are rejected), trashed or deleted items, revoked or partial permissions, location redaction without ACCESS_MEDIA_LOCATION plus `setRequireOriginal`, and job time limits and quotas for large transfers. Android 16 enforces quota even when an FGS is running, and recommends user-initiated data transfer jobs for user-initiated transfers.

### Cited Findings
- The `DATA` column path may be used for file operations, but "openFileDescriptor(Uri,String) API is recommended for better performance". Apps "must be prepared to handle any file-based I/O errors". — [MediaStore.MediaColumns reference](https://developer.android.com/reference/android/provider/MediaStore.MediaColumns)
- IS_PENDING: "only the owner of the item can open the underlying file; requests from other apps will be rejected." — [MediaStore.MediaColumns reference](https://developer.android.com/reference/android/provider/MediaStore.MediaColumns)
- Direct File access over FUSE: sequential reads are comparable to MediaStore, and random I/O can be up to 2× slower. — [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media)
- Partial access: "Treat URI access as temporary". Access to selected items "expires eventually". — [Android 14 partial photo/video access](https://developer.android.com/about/versions/14/changes/partial-photo-video-access)
- EXIF GPS requires `ACCESS_MEDIA_LOCATION` and `MediaStore.setRequireOriginal(uri)`, otherwise "Exception occurs if ACCESS_MEDIA_LOCATION permission isn't granted". — [Access media files from shared storage](https://developer.android.com/training/data-storage/shared/media)
- Android 16: jobs running concurrently with an FGS adhere to runtime quota. "If you're leveraging jobs for user initiated data transfer, consider using user initiated data transfer jobs instead." — [Android 16 behavior changes (all apps)](https://developer.android.com/about/versions/16/behavior-changes-all)
- Each job has a maximum execution time (`STOP_REASON_TIMEOUT`), independent of quota. — [JobParameters reference](https://developer.android.com/reference/android/app/job/JobParameters)
- SAF-granted URIs (for Download subfolders) need `takePersistableUriPermission` to survive reboot. — [Access documents and other files](https://developer.android.com/training/data-storage/shared/documents-files)

### Inferences
- Split the architecture. A cheap indexing job (content trigger plus generation query, finishing in seconds) stays well inside even Rare or Restricted quotas. Transfers run separately: a user-initiated data transfer job (API 34+, requires RUN_USER_INITIATED_JOBS and must be started while the app is visible), an expedited job for small items, or a typed FGS.
- Store the MediaStore content URI (`content://media/external/images/media/<id>`) in the index, not the DATA path. Re-check the row exists and `is_pending=0` before transfer.

### Gaps
- I did not fetch the current per-job maximum execution time (historically 10 min for regular jobs) for Android 14–16 from a primary source in this session.
