package dev.sharezone

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import androidx.work.Constraints
import java.io.File
import java.util.concurrent.TimeUnit

/// Once a day, when online: look for a newer release, download and verify it, then tell the user
/// (DESIGN.md §13). The notification opens the system installer; nothing installs by itself.
class UpdateWork(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val current = applicationContext.packageManager.getPackageInfo(applicationContext.packageName, 0).versionName ?: return Result.success()
        return try {
            val release = Updates.latest(current) ?: return Result.success()
            val apk = Updates.download(release, updatesDir(applicationContext))
            notifyReady(applicationContext, release.version, apk)
            Result.success()
        } catch (e: Exception) {
            // Offline, rate limited, or a bad download: try again on the next day.
            Result.success()
        }
    }

    companion object {
        private const val NAME = "sharezone-update"
        private const val CHANNEL = "updates"
        private const val NOTIFICATION = 4711

        fun updatesDir(context: Context): File = File(context.cacheDir, "updates")

        fun arm(context: Context) {
            val request = PeriodicWorkRequestBuilder<UpdateWork>(1, TimeUnit.DAYS)
                .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
                .build()
            WorkManager.getInstance(context).enqueueUniquePeriodicWork(NAME, ExistingPeriodicWorkPolicy.KEEP, request)
        }

        private fun notifyReady(context: Context, version: String, apk: File) {
            if (Build.VERSION.SDK_INT >= 33 && ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) return
            val channel = NotificationChannel(CHANNEL, "Updates", NotificationManager.IMPORTANCE_LOW)
            context.getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
            val tap = PendingIntent.getActivity(
                context, 0,
                Intent(context, UpdateInstallActivity::class.java).putExtra("apk", apk.absolutePath),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            val note = NotificationCompat.Builder(context, CHANNEL)
                .setSmallIcon(android.R.drawable.stat_sys_download_done)
                .setContentTitle("ShareZone $version is ready")
                .setContentText("Tap to install it.")
                .setContentIntent(tap)
                .setAutoCancel(true)
                .build()
            NotificationManagerCompat.from(context).notify(NOTIFICATION, note)
        }
    }
}
