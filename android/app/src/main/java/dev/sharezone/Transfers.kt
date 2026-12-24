package dev.sharezone

import android.app.ForegroundServiceStartNotAllowedException
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Uri
import android.os.BatteryManager
import android.os.Build
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.PowerManager
import android.provider.MediaStore
import android.util.Log
import android.webkit.MimeTypeMap
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONObject
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.UnifiedPush
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage
import uniffi.sharezone_ffi.FdOpener
import uniffi.sharezone_ffi.ShareZone
import uniffi.sharezone_ffi.SzException
import java.io.File
import java.util.concurrent.atomic.AtomicInteger

/**
 * Transfers on Android (DESIGN.md §6.3, §7.2): UnifiedPush wakes the app for a request, a
 * foreground service serves it or runs a download, and received files are moved into
 * `Download/ShareZone/` through MediaStore.
 */
object Transfers {
    private const val TAG = "SZ.Transfer"
    const val RECEIVED_DIR = "Download/ShareZone"
    const val CH_ACTIVE = "transfers"
    const val CH_ASK = "requests"
    const val CH_DONE = "received"
    const val PREFS = "sharezone"

    fun channels(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(CH_ACTIVE, "Transfers in progress", NotificationManager.IMPORTANCE_LOW))
        nm.createNotificationChannel(NotificationChannel(CH_ASK, "File requests", NotificationManager.IMPORTANCE_HIGH))
        nm.createNotificationChannel(NotificationChannel(CH_DONE, "Received files", NotificationManager.IMPORTANCE_DEFAULT))
    }

    /** Opens what the index stored: a content URI, or a path for share-sheet copies. */
    fun opener(ctx: Context): FdOpener = object : FdOpener {
        override fun openFd(uri: String): Int = try {
            val pfd = if (uri.startsWith("content://")) {
                ctx.contentResolver.openFileDescriptor(Uri.parse(uri), "r") ?: throw SzException.Other("can't open the file")
            } else {
                ParcelFileDescriptor.open(File(uri), ParcelFileDescriptor.MODE_READ_ONLY)
            }
            pfd.detachFd()
        } catch (e: SzException) {
            throw e
        } catch (e: Exception) {
            throw SzException.Other(e.javaClass.simpleName)
        }
    }

    /** (metered, low battery) for the request policy. */
    fun conditions(ctx: Context): Pair<Boolean, Boolean> {
        val metered = ctx.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered
        val bm = ctx.getSystemService(BatteryManager::class.java)
        val low = !bm.isCharging && bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY) in 0..15
        return metered to low
    }

    // ------------------------------------------------------------ push

    /** Ask the UnifiedPush distributor (ntfy) for an endpoint; the result arrives in [SzPushService]. */
    fun registerPush(ctx: Context) {
        if (UnifiedPush.getDistributors(ctx).isEmpty()) return
        UnifiedPush.tryUseCurrentOrDefaultDistributor(ctx) { ok -> if (ok) UnifiedPush.register(ctx) }
    }

    fun unregisterPush(ctx: Context) {
        runCatching { UnifiedPush.unregister(ctx) }
        setPushReady(ctx, false)
    }

    /** What the device settings show about wake-ups. */
    fun pushStatus(ctx: Context): String = when {
        UnifiedPush.getDistributors(ctx).isEmpty() -> "No push app installed: requests only reach this phone while ShareZone is open. Install ntfy to fix that."
        !ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getBoolean("push_ready", false) -> "Waiting for ${appName(ctx, UnifiedPush.getSavedDistributor(ctx))} to register."
        else -> "Requests wake this phone through ${appName(ctx, UnifiedPush.getAckDistributor(ctx))}."
    }

    fun appName(ctx: Context, pkg: String?): String = pkg?.let {
        runCatching { ctx.packageManager.getApplicationLabel(ctx.packageManager.getApplicationInfo(it, 0)).toString() }.getOrDefault(it)
    } ?: "the push app"

    fun setPushReady(ctx: Context, ready: Boolean) =
        ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putBoolean("push_ready", ready).apply()

    // ------------------------------------------------------------ starting work

    /** Serve a request (push, event stream, or a tap). Falls back to "tap to share" if Android refuses. */
    fun serve(ctx: Context, request: String) {
        val i = Intent(ctx, TransferService::class.java).setAction(TransferService.SERVE).putExtra("id", request)
        try {
            ctx.startForegroundService(i)
        } catch (e: Exception) {
            Log.w(TAG, "background start refused: ${e.javaClass.simpleName}")
            tapToShare(ctx, request)
        }
    }

    fun decide(ctx: Context, request: String, accept: Boolean) {
        ctx.getSystemService(NotificationManager::class.java).cancel(request.hashCode())
        ctx.startForegroundService(
            Intent(ctx, TransferService::class.java).setAction(TransferService.DECIDE).putExtra("id", request).putExtra("accept", accept),
        )
    }

    fun download(ctx: Context, zone: String, entry: String, mime: String?) = ctx.startForegroundService(
        Intent(ctx, TransferService::class.java).setAction(TransferService.DOWNLOAD)
            .putExtra("zone", zone).putExtra("entry", entry).putExtra("mime", mime),
    )

    /**
     * Auto-pull (DESIGN.md §6.4): fetch new entries of zones set to download automatically, if
     * this phone's Wi-Fi and battery rules allow it now. Android only lets the transfer service
     * start while the app is in front or stay-connected mode runs; otherwise it waits for the
     * next chance (the core retries an entry a few times, then gives up on it).
     */
    fun autoPull(ctx: Context) {
        val sz = Core.get() ?: return
        val p = runCatching { sz.transferPrefs() }.getOrNull() ?: return
        val (metered, low) = conditions(ctx)
        if ((p.wifiOnly && metered) || (p.pauseOnLowBattery && low)) return
        for (c in runCatching { sz.autoPullCandidates() }.getOrDefault(emptyList())) {
            try {
                download(ctx, c.zoneId, c.entryId, c.mime)
            } catch (e: Exception) {
                Log.i(TAG, "auto-pull deferred: ${e.javaClass.simpleName}")
                return
            }
        }
    }

    fun cancel(ctx: Context, request: String) = ctx.startForegroundService(
        Intent(ctx, TransferService::class.java).setAction(TransferService.CANCEL).putExtra("id", request),
    )

    /** Android wouldn't let the app start in the background: a tap starts the transfer. */
    fun tapToShare(ctx: Context, request: String) {
        val tap = PendingIntent.getForegroundService(
            ctx, request.hashCode(),
            Intent(ctx, TransferService::class.java).setAction(TransferService.SERVE).putExtra("id", request),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        ctx.getSystemService(NotificationManager::class.java).notify(
            request.hashCode(),
            Notification.Builder(ctx, CH_ASK)
                .setSmallIcon(android.R.drawable.ic_menu_share)
                .setContentTitle("A device wants a file")
                .setContentText("Tap to share it")
                .setContentIntent(tap).setAutoCancel(true)
                .setTimeoutAfter(3 * 60_000L)
                .build(),
        )
        val sz = Core.get() ?: return
        CoroutineScope(Dispatchers.IO).launch { runCatching { sz.markNeedsTap(request) } }
    }

    fun askNotification(ctx: Context, request: String, who: String, name: String) {
        fun action(accept: Boolean) = PendingIntent.getForegroundService(
            ctx, request.hashCode() * 2 + if (accept) 1 else 0,
            Intent(ctx, TransferService::class.java).setAction(TransferService.DECIDE).putExtra("id", request).putExtra("accept", accept),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val open = PendingIntent.getActivity(ctx, 0, Intent(ctx, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        ctx.getSystemService(NotificationManager::class.java).notify(
            request.hashCode(),
            Notification.Builder(ctx, CH_ASK)
                .setSmallIcon(android.R.drawable.ic_menu_share)
                .setContentTitle("${who.ifBlank { "Someone" }} wants a file")
                .setContentText(name)
                .setContentIntent(open)
                .addAction(Notification.Action.Builder(null, "Send", action(true)).build())
                .addAction(Notification.Action.Builder(null, "Decline", action(false)).build())
                .setTimeoutAfter(3 * 60_000L)
                .setAutoCancel(true)
                .build(),
        )
    }

    // ------------------------------------------------------------ received files

    /** Move a file the core saved privately into `Download/ShareZone/`; returns its content URI. */
    fun saveToDownloads(ctx: Context, file: File, mime: String?): Uri {
        val type = mime ?: MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.extension.lowercase()) ?: "application/octet-stream"
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, file.name)
            put(MediaStore.MediaColumns.MIME_TYPE, type)
            put(MediaStore.MediaColumns.RELATIVE_PATH, "$RECEIVED_DIR/")
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val r = ctx.contentResolver
        val uri = r.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: error("MediaStore refused the file")
        try {
            r.openOutputStream(uri)!!.use { out -> file.inputStream().use { it.copyTo(out) } }
            r.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
        } catch (e: Exception) {
            r.delete(uri, null, null)
            throw e
        }
        file.delete()
        return uri
    }

    fun open(ctx: Context, uri: String, mime: String?) {
        val i = Intent(Intent.ACTION_VIEW).setDataAndType(Uri.parse(uri), mime ?: "*/*")
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        ctx.startActivity(Intent.createChooser(i, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }

    /** The share sheet, with the file attached. */
    fun send(ctx: Context, uri: String, mime: String?) {
        val i = Intent(Intent.ACTION_SEND).setType(mime ?: "*/*").putExtra(Intent.EXTRA_STREAM, Uri.parse(uri)).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        i.clipData = android.content.ClipData.newRawUri(null, Uri.parse(uri)) // the grant follows the clip data
        ctx.startActivity(Intent.createChooser(i, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }
}

/** UnifiedPush delivery: the server's payload is `{"t":"req","id":<request id>}` (DESIGN.md §6.3). */
class SzPushService : PushService() {
    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        val keys = endpoint.pubKeySet ?: run { Log.w("SZ.Push", "endpoint without Web Push keys"); return }
        val sz = Core.get() ?: return
        val ctx = applicationContext
        CoroutineScope(Dispatchers.IO).launch {
            try {
                sz.setPushEndpoint(endpoint.url, keys.pubKey, keys.auth)
                Transfers.setPushReady(ctx, true)
                Log.i("SZ.Push", "endpoint registered")
            } catch (e: Exception) {
                Log.w("SZ.Push", "registering the endpoint failed: ${e.javaClass.simpleName}")
            }
        }
    }

    override fun onMessage(message: PushMessage, instance: String) {
        val msg = runCatching { JSONObject(String(message.content)) }.getOrNull() ?: return
        when (msg.optString("t")) {
            "req" -> msg.optString("id").takeIf { it.isNotEmpty() }?.let { Transfers.serve(this, it) }
            // A device that lacks news from this phone's list is online now (DESIGN.md §14).
            "list" -> Work.syncSoon(applicationContext)
        }
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        Log.w("SZ.Push", "registration failed: $reason")
    }

    override fun onUnregistered(instance: String) {
        Transfers.setPushReady(applicationContext, false)
        val sz = Core.get() ?: return
        CoroutineScope(Dispatchers.IO).launch { runCatching { sz.clearPushEndpoint() } }
    }
}

/**
 * Runs transfers in the foreground: serving requests (from push, the event stream or a tap)
 * and downloads the user started. Stops itself shortly after the last one ends.
 */
class TransferService : Service() {
    companion object {
        const val SERVE = "serve"
        const val DECIDE = "decide"
        const val DOWNLOAD = "download"
        const val CANCEL = "cancel"
        private const val NOTIF = 7
        private const val TAG = "SZ.Transfer"
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val active = AtomicInteger(0)
    private var watcher: Job? = null
    private var stopper: Job? = null
    private var wake: PowerManager.WakeLock? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        Transfers.channels(this)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val action = intent?.action
        try {
            startForeground(NOTIF, progressNotification("Getting ready…", null), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } catch (e: Exception) {
            Log.w(TAG, "startForeground refused: ${e.javaClass.simpleName}")
            if (action == SERVE && (Build.VERSION.SDK_INT < 31 || e is ForegroundServiceStartNotAllowedException)) {
                intent.getStringExtra("id")?.let { Transfers.tapToShare(this, it) }
            }
            stopSelf()
            return START_NOT_STICKY
        }
        val sz = Core.get()
        if (sz == null || intent == null) {
            maybeStop()
            return START_NOT_STICKY
        }
        when (action) {
            SERVE -> intent.getStringExtra("id")?.let { id -> job { serve(sz, id, null) } }
            DECIDE -> intent.getStringExtra("id")?.let { id ->
                getSystemService(NotificationManager::class.java).cancel(id.hashCode())
                val accept = intent.getBooleanExtra("accept", false)
                job { serve(sz, id, accept) }
            }
            DOWNLOAD -> {
                val zone = intent.getStringExtra("zone")
                val entry = intent.getStringExtra("entry")
                if (zone != null && entry != null) job { download(sz, zone, entry, intent.getStringExtra("mime")) }
            }
            CANCEL -> intent.getStringExtra("id")?.let { id -> job { sz.cancelTransfer(id) } }
        }
        if (watcher == null) watcher = scope.launch { watch(sz) }
        maybeStop()
        return START_NOT_STICKY
    }

    private suspend fun serve(sz: ShareZone, id: String, decision: Boolean?) {
        val (metered, low) = Transfers.conditions(this)
        val r = if (decision == null) sz.serve(id, metered, low) else sz.decide(id, decision, metered, low)
        Log.i(TAG, "request: ${r.substringBefore(':')}")
        if (r == "needs_decision") {
            val t = sz.transfers().firstOrNull { it.requestId == id }
            Transfers.askNotification(this, id, t?.peer ?: "", t?.name ?: "a file")
        }
    }

    private suspend fun download(sz: ShareZone, zone: String, entry: String, mime: String?) {
        val path = sz.download(zone, entry)
        val uri = Transfers.saveToDownloads(this, File(path), mime)
        sz.setDownloadLocation(zone, entry, uri.toString())
        val open = PendingIntent.getActivity(
            this, entry.hashCode(),
            Intent(Intent.ACTION_VIEW).setDataAndType(uri, mime ?: "*/*").addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION),
            PendingIntent.FLAG_IMMUTABLE,
        )
        getSystemService(NotificationManager::class.java).notify(
            entry.hashCode(),
            Notification.Builder(this, Transfers.CH_DONE)
                .setSmallIcon(android.R.drawable.stat_sys_download_done)
                .setContentTitle("Received ${File(path).name}")
                .setContentText("Saved in Downloads/ShareZone")
                .setContentIntent(open).setAutoCancel(true)
                .build(),
        )
    }

    private fun job(block: suspend () -> Unit) {
        active.incrementAndGet()
        stopper?.cancel()
        if (wake == null) {
            wake = getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "ShareZone:transfer")
                .apply { setReferenceCounted(false); acquire(30 * 60_000L) }
        }
        scope.launch {
            try {
                block()
            } catch (e: Exception) {
                Log.w(TAG, "transfer failed: ${e.javaClass.simpleName}")
            } finally {
                active.decrementAndGet()
                maybeStop()
            }
        }
    }

    /** Keep the ongoing notification current. */
    private suspend fun watch(sz: ShareZone) {
        val nm = getSystemService(NotificationManager::class.java)
        var shown: Pair<String, Int?>? = null
        while (scope.isActive) {
            val live = sz.transfers().filter { it.phase == "transferring" || it.phase == "requesting" || it.phase == "waiting" }
            val t = live.firstOrNull()
            if (t != null) {
                val verb = if (t.direction == "send") "Sending" else "Receiving"
                val who = if (t.peer.isBlank()) "" else if (t.direction == "send") " to ${t.peer}" else " from ${t.peer}"
                val more = if (live.size > 1) " (+${live.size - 1})" else ""
                val pct = if (t.total > 0uL && t.phase == "transferring") (t.done.toDouble() * 100 / t.total.toDouble()).toInt() else null
                val now = "$verb ${t.name}$who$more" to pct
                if (now != shown) {
                    shown = now
                    nm.notify(NOTIF, progressNotification(now.first, now.second))
                    // Android drops updates posted faster than a few per second.
                    delay(500)
                }
            }
            sz.waitTransfersChanged(2000uL)
        }
    }

    private fun progressNotification(text: String, percent: Int?): Notification =
        Notification.Builder(this, Transfers.CH_ACTIVE)
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setContentTitle("ShareZone")
            .setContentText(text)
            .setOngoing(true)
            .apply { if (percent != null) setProgress(100, percent, false) else setProgress(0, 0, true) }
            .build()

    /** Stop a little after the last transfer, so a quick follow-up reuses the endpoint. */
    private fun maybeStop() {
        if (active.get() > 0) return
        stopper?.cancel()
        stopper = scope.launch {
            delay(10_000)
            if (active.get() == 0) {
                Core.get()?.stopTransfers()
                wake?.let { if (it.isHeld) it.release() }
                wake = null
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
        }
    }

    override fun onDestroy() {
        wake?.let { if (it.isHeld) it.release() }
        scope.cancel()
        super.onDestroy()
    }
}
