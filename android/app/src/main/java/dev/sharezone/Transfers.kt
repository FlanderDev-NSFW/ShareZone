package dev.sharezone

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.ClipData
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Uri
import android.os.BatteryManager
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
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.launch
import uniffi.sharezone_ffi.ArrivedRecord
import uniffi.sharezone_ffi.ConditionsRecord
import uniffi.sharezone_ffi.Happened
import uniffi.sharezone_ffi.PairingRecord
import uniffi.sharezone_ffi.Phase
import uniffi.sharezone_ffi.Phone
import uniffi.sharezone_ffi.SendingRecord
import uniffi.sharezone_ffi.Stage
import uniffi.sharezone_ffi.SzException
import uniffi.sharezone_ffi.TransferRecord
import java.io.File

/** Where received files go, and showing files in other apps. */
object Files {
    const val RECEIVED_DIR = "Download/ShareZone"

    /** Move a finished download from the app's storage into `Download/ShareZone/`; returns its content URI. */
    fun save(ctx: Context, file: File, name: String, mime: String): Uri {
        val type = mime.takeIf { "/" in it && it != "application/octet-stream" }
            ?: MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase()) ?: "application/octet-stream"
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, name)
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

    private fun view(uri: Uri, mime: String) =
        Intent(Intent.ACTION_VIEW).setDataAndType(uri, mime).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)

    fun open(ctx: Context, uri: String, mime: String) =
        ctx.startActivity(Intent.createChooser(view(Uri.parse(uri), mime), null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))

    /** The share sheet, with the file attached. */
    fun send(ctx: Context, uri: String, mime: String) {
        val i = Intent(Intent.ACTION_SEND).setType(mime).putExtra(Intent.EXTRA_STREAM, Uri.parse(uri)).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        i.clipData = ClipData.newRawUri(null, Uri.parse(uri)) // the grant follows the clip data
        ctx.startActivity(Intent.createChooser(i, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }

    fun opens(ctx: Context, id: Int, uri: Uri, mime: String): PendingIntent = PendingIntent.getActivity(ctx, id, view(uri, mime), PendingIntent.FLAG_IMMUTABLE)
}

/** What Rust asks of this phone. */
class Handset(private val ctx: Context) : Phone {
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

    override fun keep(file: ArrivedRecord): String = try {
        val uri = Files.save(ctx, File(file.path), file.name, file.mime)
        Notes.received(ctx, file, uri)
        uri.toString()
    } catch (e: Exception) {
        File(file.path).delete()
        throw SzException.Other(e.javaClass.simpleName)
    }

    override fun conditions(): ConditionsRecord {
        val bm = ctx.getSystemService(BatteryManager::class.java)
        return ConditionsRecord(
            metered = ctx.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered,
            lowBattery = !bm.isCharging && bm.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY) in 0..15,
        )
    }
}

// ---------------------------------------------------------------- notifications

object Notes {
    const val CH_ACTIVE = "transfers"
    private const val CH_ASK = "requests"
    private const val CH_DONE = "received"
    private const val TAP = 9

    /** The app is in front and shows all this itself. */
    @Volatile var visible = false

    /** Questions and codes that are shown as notifications now. */
    private var shown = emptySet<String>()

    fun channels(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(CH_ACTIVE, "Running in the background", NotificationManager.IMPORTANCE_LOW))
        nm.createNotificationChannel(NotificationChannel(CH_ASK, "Questions and codes to compare", NotificationManager.IMPORTANCE_HIGH))
        nm.createNotificationChannel(NotificationChannel(CH_DONE, "Received files", NotificationManager.IMPORTANCE_DEFAULT))
        // Of an earlier process: nobody waits for the answer any more.
        nm.activeNotifications.filter { it.tag != null && it.notification.channelId == CH_ASK }.forEach { nm.cancel(it.tag, it.id) }
    }

    private fun builder(ctx: Context, channel: String, title: String, text: String) = Notification.Builder(ctx, channel)
        .setSmallIcon(if (channel == CH_DONE) android.R.drawable.stat_sys_download_done else android.R.drawable.ic_menu_share)
        .setContentTitle(title).setContentText(text)
        .setStyle(Notification.BigTextStyle().bigText(text))

    fun app(ctx: Context): PendingIntent =
        PendingIntent.getActivity(ctx, 0, Intent(ctx, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP), PendingIntent.FLAG_IMMUTABLE)

    /** Title and text for each question and code that waits for this user, by tag. */
    fun open(transfers: List<TransferRecord>, pairings: List<PairingRecord>, zoneName: (String) -> String): Map<String, Pair<String, String>> =
        transfers.filter { it.phase == Phase.Question }.associate { "ask-${it.id}" to ("${it.who} wants a file" to it.name) } +
            pairings.filter { it.zoneId != null }.mapNotNull { p ->
                val s = p.stage as? Stage.Compare ?: return@mapNotNull null
                "code-${p.id}" to ("${s.who} opened your link" to "Open ShareZone to compare the code and let them into “${zoneName(p.zoneId!!)}”.")
            }

    /** Questions and codes, while the app isn't there to show them. */
    @Synchronized
    fun show(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java)
        val now = if (visible) emptyMap() else open(Core.transfers.value, Core.pairings.value) { id -> Core.zones.value.firstOrNull { it.id == id }?.name ?: "your zone" }
        (shown - now.keys).forEach { nm.cancel(it, 1) }
        for ((tag, what) in now.filterKeys { it !in shown }) {
            val b = builder(ctx, CH_ASK, what.first, what.second).setContentIntent(app(ctx)).setAutoCancel(true)
            if (tag.startsWith("ask-")) {
                val id = tag.removePrefix("ask-").toLong()
                b.addAction(Notification.Action.Builder(null, "Send", TransferService.answer(ctx, id, true)).build())
                b.addAction(Notification.Action.Builder(null, "Decline", TransferService.answer(ctx, id, false)).build())
            }
            nm.notify(tag, 1, b.build())
        }
        shown = now.keys
    }

    fun received(ctx: Context, f: ArrivedRecord, uri: Uri) = ctx.getSystemService(NotificationManager::class.java).notify(
        f.fileId.hashCode(),
        builder(ctx, CH_DONE, "Received ${f.name}", "From ${f.who}, saved in Downloads/ShareZone")
            .setContentIntent(Files.opens(ctx, f.fileId.hashCode(), uri, f.mime)).setAutoCancel(true).build(),
    )

    fun happened(ctx: Context, what: Happened) {
        val (tag, title, text) = when (what) {
            is Happened.Removed -> Triple("removed-${what.zone}", "You're no longer in a zone", "Someone removed you or this phone from “${what.zone}”.")
            is Happened.NewPhrase -> Triple("phrase", "New recovery phrase", "It was made on your device “${what.madeOn}”. Open ShareZone to say whether that was you.")
            is Happened.Copied -> Triple("copied-${what.zone}", "Copied to another device", "ShareZone's data from here is also in use on another device. In “${what.zone}”, this one is a device of its own now, marked as a copy.")
        }
        val b = builder(ctx, if (what is Happened.NewPhrase) CH_ASK else CH_DONE, title, text)
        ctx.getSystemService(NotificationManager::class.java).notify(tag, 1, b.setContentIntent(app(ctx)).setAutoCancel(true).build())
    }

    /** Android wouldn't let the app do more in the background: a tap does. */
    fun tapToGoOnline(ctx: Context) {
        val tap = PendingIntent.getForegroundService(ctx, 0, TransferService.intent(ctx, TransferService.KNOCK), PendingIntent.FLAG_IMMUTABLE)
        ctx.getSystemService(NotificationManager::class.java).notify(
            TAP,
            builder(ctx, CH_ASK, "Someone in your zones wants a file", "Android stops ShareZone in the background. Tap to go online, then they can try again.")
                .setContentIntent(tap).setAutoCancel(true).setTimeoutAfter(3 * 60_000L).build(),
        )
    }
}

// ---------------------------------------------------------------- the service

/**
 * Keeps the app running and connected while files are on their way, a question or an invitation is
 * open, or someone knocked. Ends shortly after that.
 */
class TransferService : Service() {
    companion object {
        /** Something is going on already. */
        const val WATCH = "watch"
        const val KNOCK = "knock"
        private const val DECIDE = "decide"
        private const val CANCEL = "cancel"
        private const val NOTIF = 7
        private const val TAG = "SZ.Transfer"
        /** Whoever knocks gives up after 25 seconds. */
        const val KNOCK_MS = 40_000L

        fun intent(ctx: Context, action: String): Intent = Intent(ctx, TransferService::class.java).setAction(action)

        /** `false`: Android doesn't allow it now, because the app is in the background. */
        fun start(ctx: Context, action: String): Boolean = try {
            ctx.startForegroundService(intent(ctx, action))
            true
        } catch (e: Exception) {
            Log.i(TAG, "background start refused: ${e.javaClass.simpleName}")
            false
        }

        fun answer(ctx: Context, transfer: Long, yes: Boolean): PendingIntent = PendingIntent.getForegroundService(
            ctx, transfer.toInt() * 2 + if (yes) 1 else 0,
            intent(ctx, DECIDE).putExtra("run", Core.run).putExtra("id", transfer).putExtra("yes", yes),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )

        /** Text, percent and whether an invitation can be taken back from the notification. */
        fun describe(transfers: List<TransferRecord>, sending: List<SendingRecord>, pairings: List<PairingRecord>): Triple<String, Int?, Boolean> {
            fun percent(done: ULong, total: ULong) = if (total > 0uL) (done.toDouble() * 100 / total.toDouble()).toInt() else null
            val getting = transfers.filter { it.phase == Phase.Moving || it.phase == Phase.Asking }
            val n = getting.size + sending.size
            val more = if (n > 1) " (+${n - 1})" else ""
            sending.firstOrNull()?.let { return Triple("Sending ${it.name} to ${it.who}$more", percent(it.done, it.total), false) }
            getting.firstOrNull()?.let { return Triple("Receiving ${it.name} from ${it.who}$more", if (it.phase == Phase.Moving) percent(it.done, it.total) else null, false) }
            if (transfers.any { it.phase == Phase.Question }) return Triple("Someone wants a file", null, false)
            if (pairings.any { it.stage is Stage.Compare }) return Triple("Compare the code to go on", null, false)
            if (pairings.any { it.stage == Stage.Working }) return Triple("Joining…", null, false)
            if (pairings.any { it.zoneId != null && it.stage == Stage.Waiting }) return Triple("Waiting for someone to open your link", null, true)
            if (pairings.any { it.stage == Stage.Waiting }) return Triple("Opening a link…", null, false)
            return Triple("Connected…", null, false)
        }
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var watcher: Job? = null
    private var stopper: Job? = null
    @Volatile private var knockedUntil = 0L
    private var wake: PowerManager.WakeLock? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        try {
            startForeground(NOTIF, progress(Triple("Connected…", null, false)), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } catch (e: Exception) {
            Log.w(TAG, "startForeground refused: ${e.javaClass.simpleName}")
            if (intent?.action == KNOCK) Notes.tapToGoOnline(this)
            stopSelf()
            return START_NOT_STICKY
        }
        Awake.hold("service")
        when (intent?.action) {
            KNOCK -> knockedUntil = System.nanoTime() / 1_000_000 + KNOCK_MS
            DECIDE -> if (intent.getStringExtra("run") == Core.run) Core.now()?.decide(intent.getLongExtra("id", -1).toULong(), intent.getBooleanExtra("yes", false))
            CANCEL -> Core.now()?.let { sz -> Core.pairings.value.filter { it.stage == Stage.Waiting }.forEach { sz.cancelPairing(it.id) } }
        }
        if (watcher == null) watcher = scope.launch { watch() }
        // The one before may have been about to end.
        stopSoon()
        return START_NOT_STICKY
    }

    /** Keep the ongoing notification current, and end once there's nothing to do. */
    private suspend fun watch() {
        val nm = getSystemService(NotificationManager::class.java)
        var last: Triple<String, Int?, Boolean>? = null
        combine(Core.transfers, Core.sending, Core.pairings) { t, s, p -> Triple(t, s, p) }.conflate().collect { (t, s, p) ->
            val now = describe(t, s, p)
            // Not for an invitation, which may be open for a day.
            stayAwake(s.isNotEmpty() || t.any { it.phase !is Phase.Failed } || knocked())
            stopSoon()
            if (now != last) {
                last = now
                nm.notify(NOTIF, progress(now))
                delay(500) // Android drops updates posted faster than a few per second
            }
        }
    }

    private fun knocked() = System.nanoTime() / 1_000_000 < knockedUntil

    @Synchronized
    private fun stayAwake(on: Boolean) {
        if (on && wake?.isHeld != true) {
            wake = getSystemService(PowerManager::class.java).newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "ShareZone:transfer")
                .apply { setReferenceCounted(false); acquire(60 * 60_000L) }
        } else if (!on) {
            wake?.takeIf { it.isHeld }?.release()
        }
    }

    private fun progress(now: Triple<String, Int?, Boolean>): Notification {
        val (text, percent, cancel) = now
        return Notification.Builder(this, Notes.CH_ACTIVE)
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setContentTitle("ShareZone").setContentText(text)
            .setContentIntent(Notes.app(this)).setOngoing(true)
            .apply {
                if (percent != null) setProgress(100, percent, false)
                if (cancel) addAction(Notification.Action.Builder(null, "Cancel the link", PendingIntent.getForegroundService(this@TransferService, 1, intent(this@TransferService, CANCEL), PendingIntent.FLAG_IMMUTABLE)).build())
            }
            .build()
    }

    /** A little later, so that the next one doesn't have to connect anew. */
    @Synchronized
    private fun stopSoon() {
        stopper?.cancel()
        if (Core.active.value) return
        stopper = scope.launch {
            if (knocked()) {
                stayAwake(true)
                delay((knockedUntil - System.nanoTime() / 1_000_000).coerceAtLeast(0))
            }
            delay(5_000)
            if (!Core.active.value) {
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
        }
    }

    override fun onDestroy() {
        stayAwake(false)
        Awake.release("service")
        scope.cancel()
        super.onDestroy()
    }
}
