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
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import org.unifiedpush.android.connector.UnifiedPush

/**
 * The setup check (DESIGN.md §7.3): everything that decides whether files are found and others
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
        val push: Push.State,
        val pushAppExempt: Boolean,
        val allFiles: Boolean,
        val presence: Boolean,
    ) {
        /** Things that stop ShareZone from working well (optional extras don't count). */
        val problems: Int
            get() = listOf(!media, !notifications, !batteryExempt, pushApp == null && !presence, push == Push.State.Waiting && !presence,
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
            push = Push.state(ctx),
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
fun HealthPage(s: Health.State, onRequestAccess: () -> Unit, does: Actions) {
    val ctx = LocalContext.current
    Text(when (s.problems) {
        0 -> "Everything is set up."
        1 -> "One thing needs attention. It's fixed in Android's settings; come back here afterwards."
        else -> "${s.problems} things need attention. Each one is fixed in Android's settings; come back here afterwards."
    })
    Check(s.media, "Photos and videos", when {
        s.media -> "ShareZone sees new photos, videos and screenshots."
        s.partialMedia -> "Only photos you picked are visible, so new ones are missed."
        else -> "ShareZone can't see your photos and videos."
    }) { Button(onClick = onRequestAccess) { Text("Allow access") } }
    Check(s.notifications, "Notifications", if (s.notifications) "You hear of it when someone wants a file or opens your link." else "You won't hear of it when someone wants a file or opens your link.") {
        Button(onClick = { Health.openNotificationSettings(ctx) }) { Text("Allow notifications") }
    }
    Check(s.batteryExempt, "Battery: ShareZone unrestricted",
        if (s.batteryExempt) "Android lets ShareZone send a file when someone wakes it." else "Android may stop ShareZone when someone wants a file; you'd get a notification to tap instead.") {
        Button(onClick = { Health.requestBatteryExemption(ctx) }) { Text("Allow") }
    }
    when {
        s.presence -> Check(true, "Wake-ups", "Stay-connected mode is on, so no push app is needed.") {}
        s.pushApp == null -> Check(false, "Wake-ups: push app",
            "No UnifiedPush app is installed, so others only reach this phone while ShareZone is open. Install ntfy (or turn on stay-connected mode below).") {
            Button(onClick = { Health.installPushApp(ctx) }) { Text("Get ntfy") }
        }
        else -> {
            val app = Push.appName(ctx, s.pushApp)
            Check(s.push != Push.State.Waiting, "Wake-ups: $app", Push.status(ctx)) { Button(does::setUpPush) { Text("Set up again") } }
            Check(s.pushAppExempt, "Battery: $app unrestricted",
                if (s.pushAppExempt) "The push app can stay connected." else "If Android stops the push app, nobody can wake this phone any more. Set its battery usage to \"Unrestricted\".") {
                Button(onClick = { Health.openAppSettings(ctx, s.pushApp) }) { Text("Open its settings") }
            }
        }
    }
    Health.oemAdvice()?.let { (tip, url) ->
        Check(null, "Your phone's maker", tip) { OutlinedButton(onClick = { Health.openUrl(ctx, url) }) { Text("Step-by-step guide") } }
    }
    Group("Optional") {
        Toggle("Share all new downloads", s.allFiles, "Also PDFs, archives and other files in Download, not only photos and videos. Needs \"All files access\".") { Health.allFilesAccess(ctx) }
        Toggle("Stay connected", s.presence, "Keeps this phone reachable with a permanent notification, for phones whose maker stops push apps. Uses a little more battery.", does::setPresence)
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
 * Stay-connected mode (DESIGN.md §7.2): a long-lived `connectedDevice` service with a permanent
 * notification keeps this phone reachable, so that no push app is needed. Restarted after a
 * reboot.
 */
object Presence {
    private const val KEY = "presence"

    fun enabled(ctx: Context) = ctx.getSharedPreferences(Core.PREFS, Context.MODE_PRIVATE).getBoolean(KEY, false)

    fun set(ctx: Context, on: Boolean) {
        ctx.getSharedPreferences(Core.PREFS, Context.MODE_PRIVATE).edit().putBoolean(KEY, on).apply()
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
        val n = Notification.Builder(this, Notes.CH_ACTIVE)
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setContentTitle("ShareZone is connected")
            .setContentText("Others can get your files right away.")
            .setContentIntent(Notes.app(this))
            .setOngoing(true)
            .build()
        try {
            startForeground(NOTIF, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } catch (e: Exception) {
            Log.w("SZ.Presence", "foreground refused: ${e.javaClass.simpleName}")
            stopSelf()
            return START_NOT_STICKY
        }
        Awake.hold("presence")
        // After an update from the app with accounts there's nobody to be connected with yet.
        scope.launch { if (Core.get() == null) stopSelf() }
        return START_STICKY
    }

    override fun onDestroy() {
        scope.cancel()
        Awake.release("presence")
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
