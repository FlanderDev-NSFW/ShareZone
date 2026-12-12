package dev.sharezone.spike

import android.app.Notification
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.IBinder
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import uniffi.sz_ffi.irohProbe

/** Stands in for "serve a requested file": goes foreground, brings iroh online via our relay, stops. */
class TransferService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val t = intent?.getLongExtra("t", 0L) ?: 0L
        val notif = Notification.Builder(this, SpikeApp.CH_TRANSFER)
            .setSmallIcon(android.R.drawable.ic_menu_share)
            .setContentTitle("ShareZone spike")
            .setContentText("Serving a request…")
            .build()
        try {
            startForeground(1, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
            L.log("D: FGS running (connectedDevice) +${System.currentTimeMillis() - t}ms after push")
        } catch (e: Exception) {
            L.log("D: startForeground FAILED: ${e::class.simpleName}: ${e.message}")
            stopSelf(); return START_NOT_STICKY
        }
        scope.launch {
            try {
                val p = irohProbe(RELAY, 15_000uL)
                L.log("D: iroh online from background: relay=${p.homeRelay} online=${p.onlineMs}ms (+${System.currentTimeMillis() - t}ms after push)")
            } catch (e: Exception) {
                L.log("D: iroh from background FAILED: $e")
            }
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
        }
        return START_NOT_STICKY
    }
}
