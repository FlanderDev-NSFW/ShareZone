package dev.sharezone.spike

import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.os.PowerManager
import org.json.JSONObject
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage
import java.io.File

class SpikePushService : PushService() {
    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        L.log("D: onNewEndpoint ${endpoint.url} temp=${endpoint.temporary}")
        File(filesDir, "endpoint.json").writeText(
            JSONObject()
                .put("url", endpoint.url)
                .put("p256dh", endpoint.pubKeySet?.pubKey)
                .put("auth", endpoint.pubKeySet?.auth)
                .toString()
        )
    }

    override fun onMessage(message: PushMessage, instance: String) {
        val now = System.currentTimeMillis()
        val text = String(message.content)
        val sent = Regex("sent=(\\d+)").find(text)?.groupValues?.get(1)?.toLongOrNull()
        val pm = getSystemService(PowerManager::class.java)
        L.log(
            "D: onMessage decrypted=${message.decrypted} '$text' latency=${sent?.let { now - it } ?: "?"}ms " +
                "idle=${pm.isDeviceIdleMode} ignoringBattOpt=${pm.isIgnoringBatteryOptimizations(packageName)}"
        )
        try {
            startForegroundService(Intent(this, TransferService::class.java).putExtra("t", now).putExtra("msg", text))
            L.log("D: startForegroundService OK")
        } catch (e: Exception) {
            L.log("D: startForegroundService DENIED: ${e::class.simpleName}: ${e.message}")
            val pi = PendingIntent.getActivity(
                this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
            )
            getSystemService(NotificationManager::class.java).notify(
                2,
                Notification.Builder(this, SpikeApp.CH_ASK)
                    .setSmallIcon(android.R.drawable.ic_menu_share)
                    .setContentTitle("Tap to share")
                    .setContentText("A device requested a file")
                    .setContentIntent(pi).setAutoCancel(true).build(),
            )
        }
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        L.log("D: onRegistrationFailed $reason")
    }

    override fun onUnregistered(instance: String) {
        L.log("D: onUnregistered")
    }
}
