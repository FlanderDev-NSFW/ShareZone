package dev.sharezone

import android.Manifest
import android.annotation.SuppressLint
import android.app.Notification
import android.app.Service
import android.content.ActivityNotFoundException
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.Uri
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.provider.Settings
import android.util.Log
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.launch
import org.unifiedpush.android.connector.UnifiedPush
import uniffi.sharezone_ffi.EventListener

/**
 * The setup check (DESIGN.md §7.3): everything that decides whether files are found and requests
 * reach this phone, re-evaluated on every resume, each with the action that fixes it.
 */
object Health {
    data class State(
        val media: Boolean,
        val partialMedia: Boolean,
        val notifications: Boolean,
        val batteryExempt: Boolean,
        /** The UnifiedPush app (package), if one is installed. */
        val pushApp: String?,
        val pushReady: Boolean,
        val pushAppExempt: Boolean,
        val allFiles: Boolean,
        val presence: Boolean,
    ) {
        /** Things that stop ShareZone from working well (optional extras don't count). */
        val problems: Int
            get() = listOf(!media, !notifications, !batteryExempt, pushApp == null && !presence, pushApp != null && !pushReady && !presence,
                pushApp != null && !pushAppExempt && !presence).count { it }
    }

    fun check(ctx: Context): State {
        val access = MediaScanner.access(ctx)
        val pm = ctx.getSystemService(PowerManager::class.java)
        val push = UnifiedPush.getAckDistributor(ctx) ?: UnifiedPush.getDistributors(ctx).firstOrNull()
        return State(
            media = access.media,
            partialMedia = access.partial,
            notifications = Build.VERSION.SDK_INT < 33 ||
                ContextCompat.checkSelfPermission(ctx, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED,
            batteryExempt = pm.isIgnoringBatteryOptimizations(ctx.packageName),
            pushApp = push,
            pushReady = Transfers.pushStatus(ctx).startsWith("Requests wake"),
            pushAppExempt = push != null && pm.isIgnoringBatteryOptimizations(push),
            allFiles = access.allFiles,
            presence = Presence.enabled(ctx),
        )
    }

    /** Makers known to stop background apps (dontkillmyapp.com), with where to look. */
    fun oemAdvice(): Pair<String, String>? {
        val m = Build.MANUFACTURER.lowercase()
        val tip = when {
            m.contains("xiaomi") || m.contains("redmi") || m.contains("poco") ->
                "Settings → Apps → ShareZone and ntfy: Autostart on, Battery saver \"No restrictions\"; lock both in the recent apps list."
            m.contains("samsung") -> "Settings → Battery → Background usage limits: add ShareZone and ntfy to \"Never sleeping apps\"."
            m.contains("huawei") || m.contains("honor") -> "Settings → Battery → App launch: set ShareZone and ntfy to \"Manage manually\" with everything on."
            m.contains("oneplus") || m.contains("oppo") || m.contains("realme") ->
                "Settings → Battery → Battery optimization: \"Don't optimize\" for both; allow auto-launch and background activity."
            m.contains("vivo") || m.contains("iqoo") -> "Settings → Battery → Background power consumption: allow ShareZone and ntfy."
            m.contains("asus") || m.contains("meizu") || m.contains("lenovo") || m.contains("motorola") || m.contains("nokia") || m.contains("sony") ->
                "This maker's battery manager may stop apps in the background; the page below lists the switches to change."
            else -> return null
        }
        val slug = m.replace(" ", "-").substringBefore("-")
        return tip to "https://dontkillmyapp.com/$slug"
    }

    @SuppressLint("BatteryLife") // the user taps this; a direct request is what the design asks for
    fun requestBatteryExemption(ctx: Context) = launch(ctx,
        Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:${ctx.packageName}")),
        Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))

    fun openAppSettings(ctx: Context, pkg: String) =
        launch(ctx, Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:$pkg")))

    fun openNotificationSettings(ctx: Context) =
        launch(ctx, Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, ctx.packageName),
            Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:${ctx.packageName}")))

    fun installPushApp(ctx: Context) = launch(ctx,
        Intent(Intent.ACTION_VIEW, Uri.parse("market://details?id=io.heckel.ntfy")),
        Intent(Intent.ACTION_VIEW, Uri.parse("https://f-droid.org/packages/io.heckel.ntfy/")))

    fun allFilesAccess(ctx: Context) {
        if (Build.VERSION.SDK_INT < 30) return
        launch(ctx, Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:${ctx.packageName}")),
            Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION))
    }

    fun openUrl(ctx: Context, url: String) = launch(ctx, Intent(Intent.ACTION_VIEW, Uri.parse(url)))

    private fun launch(ctx: Context, vararg intents: Intent) {
        for (i in intents) {
            try {
                ctx.startActivity(i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                return
            } catch (_: ActivityNotFoundException) {
            } catch (_: SecurityException) {
            }
        }
    }
}

@Composable
fun HealthScreen(vm: AppViewModel, onRequestAccess: () -> Unit) {
    val ctx = LocalContext.current
    val h by vm.health.collectAsStateWithLifecycle()
    val s = h ?: return
    LazyColumn(Modifier.fillMaxSize().padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        item {
            Text(if (s.problems == 0) "Everything is set up." else "${s.problems} thing(s) need attention. Each one is fixed in Android's settings; come back here afterwards.",
                style = MaterialTheme.typography.bodyMedium)
        }
        item {
            Check(s.media, "Photos and videos", when {
                s.media -> "ShareZone sees new photos, videos and screenshots."
                s.partialMedia -> "Only photos you picked are visible, so new ones are missed."
                else -> "ShareZone can't see your photos and videos."
            }) { Button(onClick = onRequestAccess) { Text("Allow access") } }
        }
        item {
            Check(s.notifications, "Notifications", if (s.notifications) "Requests and progress can be shown." else "Requests from other people can't be shown.") {
                Button(onClick = { Health.openNotificationSettings(ctx) }) { Text("Allow notifications") }
            }
        }
        item {
            Check(s.batteryExempt, "Battery: ShareZone unrestricted",
                if (s.batteryExempt) "Android lets ShareZone start a transfer when a request wakes it." else "Android may refuse to start a transfer in the background; you'd get a \"tap to share\" notification instead.") {
                Button(onClick = { Health.requestBatteryExemption(ctx) }) { Text("Allow") }
            }
        }
        item {
            when {
                s.presence -> Check(true, "Wake-ups", "Stay-connected mode is on, so no push app is needed.") {}
                s.pushApp == null -> Check(false, "Wake-ups: push app",
                    "No UnifiedPush app is installed, so requests only reach this phone while ShareZone is open. Install ntfy (or turn on stay-connected mode below).") {
                    Button(onClick = { Health.installPushApp(ctx) }) { Text("Get ntfy") }
                }
                else -> Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Check(s.pushReady, "Wake-ups: ${Transfers.appName(ctx, s.pushApp)}", Transfers.pushStatus(ctx)) {
                        Button(onClick = vm::setUpPush) { Text("Set up again") }
                    }
                    Check(s.pushAppExempt, "Battery: ${Transfers.appName(ctx, s.pushApp)} unrestricted",
                        if (s.pushAppExempt) "The push app can stay connected." else "If Android stops the push app, requests no longer wake this phone. Set its battery usage to \"Unrestricted\".") {
                        Button(onClick = { Health.openAppSettings(ctx, s.pushApp) }) { Text("Open its settings") }
                    }
                }
            }
        }
        Health.oemAdvice()?.let { (tip, url) ->
            item {
                Check(null, "Your phone's maker", tip) { OutlinedButton(onClick = { Health.openUrl(ctx, url) }) { Text("Step-by-step guide") } }
            }
        }
        item {
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("Optional", style = MaterialTheme.typography.titleMedium)
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f)) {
                            Text("Share all new downloads")
                            Text("Also PDFs, archives and other files in Download, not only photos and videos. Needs \"All files access\".",
                                style = MaterialTheme.typography.bodySmall)
                        }
                        Switch(s.allFiles, { Health.allFilesAccess(ctx) })
                    }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f)) {
                            Text("Stay connected")
                            Text("Keeps a connection to the server with a permanent notification, for phones whose maker stops push apps. Uses a little more battery.",
                                style = MaterialTheme.typography.bodySmall)
                        }
                        Switch(s.presence, { vm.setPresence(it) })
                    }
                }
            }
        }
    }
}

/** One line of the check: `ok` null = advice only. */
@Composable
private fun Check(ok: Boolean?, title: String, text: String, action: @Composable () -> Unit) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            val mark = when (ok) {
                true -> "✓ "
                false -> "⚠ "
                null -> ""
            }
            Text(mark + title, style = MaterialTheme.typography.titleMedium,
                color = if (ok == false) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurface)
            Text(text, style = MaterialTheme.typography.bodySmall)
            if (ok != true) action()
        }
    }
}

// ---------------------------------------------------------------- presence mode

/**
 * Stay-connected mode (DESIGN.md §7.2 `PresenceService`): a long-lived `connectedDevice` service
 * with a permanent notification keeps the event stream open, so requests arrive without a push
 * app. Restarted after a reboot.
 */
object Presence {
    /** Event kinds the service received, for the screen if one is open. */
    val events = MutableSharedFlow<String>(extraBufferCapacity = 64)
    /** Among [events]: the service ended, the screen needs an event stream of its own again. */
    const val STOPPED = "service_stopped"

    private const val KEY = "presence"

    fun enabled(ctx: Context) = ctx.getSharedPreferences(Transfers.PREFS, Context.MODE_PRIVATE).getBoolean(KEY, false)

    fun set(ctx: Context, on: Boolean) {
        ctx.getSharedPreferences(Transfers.PREFS, Context.MODE_PRIVATE).edit().putBoolean(KEY, on).apply()
        if (on) start(ctx) else ctx.stopService(Intent(ctx, PresenceService::class.java))
    }

    fun start(ctx: Context) {
        if (!enabled(ctx)) return
        try {
            ContextCompat.startForegroundService(ctx, Intent(ctx, PresenceService::class.java))
        } catch (e: Exception) {
            Log.w("SZ.Presence", "not started: ${e.javaClass.simpleName}")
        }
    }
}

class PresenceService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val n: Notification = Notification.Builder(this, Transfers.CH_ACTIVE)
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setContentTitle("ShareZone is connected")
            .setContentText("Requests for your files arrive right away.")
            .setOngoing(true)
            .build()
        try {
            startForeground(NOTIF, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } catch (e: Exception) {
            Log.w("SZ.Presence", "foreground refused: ${e.javaClass.simpleName}")
            stopSelf()
            return START_NOT_STICKY
        }
        val sz = Core.get()
        if (sz == null || !sz.isSignedIn()) {
            stopSelf()
            return START_NOT_STICKY
        }
        val ctx = applicationContext
        scope.launch {
            runCatching { sz.goOnline() }
            // Called on the thread that runs all of the core's requests: never wait for one here.
            sz.startEvents(object : EventListener {
                override fun onConnected(resync: Boolean) {
                    scope.launch { runCatching { sz.incomingRequests() }.getOrDefault(emptyList()).forEach { Transfers.serve(ctx, it) } }
                    Work.syncSoon(ctx)
                }

                override fun onEvent(kind: String, zoneId: String?, serve: String?) {
                    if (serve != null) Transfers.serve(ctx, serve)
                    Presence.events.tryEmit(kind)
                    if (kind.startsWith("entry_") || kind == "roster_changed" || kind == "keys_updated" || kind == "zone_updated" || kind == "device_changed") Work.syncSoon(ctx)
                }

                override fun onDisconnected(reason: String) {}
            })
        }
        return START_STICKY
    }

    override fun onDestroy() {
        scope.cancel()
        Core.get()?.stopEvents()
        // That also ended the stream of the app's screen, if it already started its own.
        Presence.events.tryEmit(Presence.STOPPED)
        super.onDestroy()
    }

    companion object {
        const val NOTIF = 8
    }
}

/** Restart stay-connected mode after a reboot or an app update. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED || intent.action == Intent.ACTION_MY_PACKAGE_REPLACED) Presence.start(context)
    }
}
