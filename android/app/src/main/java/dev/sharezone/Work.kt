package dev.sharezone

import android.content.Context
import android.provider.MediaStore
import android.util.Log
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import java.time.Duration
import java.util.concurrent.TimeUnit

/** Background layer for detection and listing (DESIGN.md §7.2). No polling loops. */
object Work {
    private const val INDEX = "media-index"
    private const val SYNC = "metadata-sync"
    private const val SAFETY = "safety-net"
    private const val CATCH_UP = "catch-up"

    fun armAll(ctx: Context) {
        armIndex(ctx, ExistingWorkPolicy.KEEP)
        // WorkManager re-creates its jobs when it thinks the app was force-stopped (also after
        // updates), and a content trigger that had already fired is lost with them: seen on a
        // Pixel, where the change that started the process was never indexed. The scan is
        // cursor-based, so one catch-up per process start costs a single query when idle.
        val catchUp = OneTimeWorkRequestBuilder<CatchUpWorker>().build()
        WorkManager.getInstance(ctx).enqueueUniqueWork(CATCH_UP, ExistingWorkPolicy.KEEP, catchUp)
        val safety = PeriodicWorkRequestBuilder<SafetyNetWorker>(3, TimeUnit.HOURS)
            .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
            .build()
        WorkManager.getInstance(ctx).enqueueUniquePeriodicWork(SAFETY, ExistingPeriodicWorkPolicy.KEEP, safety)
    }

    /**
     * One-shot worker that fires when MediaStore images/videos (or files, with All files access)
     * change. The running worker re-arms with APPEND_OR_REPLACE (REPLACE would cancel itself);
     * app start uses KEEP so it doesn't stack a second trigger.
     */
    fun armIndex(ctx: Context, policy: ExistingWorkPolicy = ExistingWorkPolicy.APPEND_OR_REPLACE) {
        val c = Constraints.Builder()
            .addContentUriTrigger(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, true)
            .addContentUriTrigger(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, true)
            .apply { if (MediaScanner.access(ctx).allFiles) addContentUriTrigger(MediaStore.Files.getContentUri("external"), true) }
            .setTriggerContentUpdateDelay(Duration.ofSeconds(3))
            .setTriggerContentMaxDelay(Duration.ofSeconds(45))
            .build()
        val req = OneTimeWorkRequestBuilder<MediaIndexWorker>().setConstraints(c).build()
        WorkManager.getInstance(ctx).enqueueUniqueWork(INDEX, policy, req)
    }

    /** Hash, thumbnail, encrypt and upload; then fetch other devices' entries. */
    fun syncSoon(ctx: Context) {
        val req = OneTimeWorkRequestBuilder<MetadataSyncWorker>()
            .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
            .build()
        WorkManager.getInstance(ctx).enqueueUniqueWork(SYNC, ExistingWorkPolicy.APPEND_OR_REPLACE, req)
    }
}

class MediaIndexWorker(ctx: Context, params: WorkerParameters) : CoroutineWorker(ctx, params) {
    override suspend fun doWork(): Result {
        try {
            val sz = Core.get() ?: return Result.success()
            if (MediaScanner.scan(applicationContext, sz) > 0) Work.syncSoon(applicationContext)
        } catch (e: Exception) {
            Log.w("SZ.Work", "index failed: ${e.javaClass.simpleName}")
        } finally {
            Work.armIndex(applicationContext) // content-URI triggers are one-shot
        }
        return Result.success()
    }
}

/** Index whatever changed while no trigger was armed (see [Work.armAll]). */
class CatchUpWorker(ctx: Context, params: WorkerParameters) : CoroutineWorker(ctx, params) {
    override suspend fun doWork(): Result {
        try {
            val sz = Core.get() ?: return Result.success()
            if (MediaScanner.scan(applicationContext, sz) > 0) Work.syncSoon(applicationContext)
        } catch (e: Exception) {
            Log.w("SZ.Work", "catch-up failed: ${e.javaClass.simpleName}")
        }
        return Result.success()
    }
}

class MetadataSyncWorker(ctx: Context, params: WorkerParameters) : CoroutineWorker(ctx, params) {
    override suspend fun doWork(): Result {
        val sz = Core.get() ?: return Result.success()
        if (!sz.isSignedIn()) return Result.success()
        return try {
            MediaScanner.hashPending(applicationContext, sz)
            val r = sz.syncAll()
            val failed = r.count { it.error != null }
            Log.i("SZ.Work", "sync: ${r.size} zone(s), published ${r.sumOf { it.published.toInt() }}, fetched ${r.sumOf { it.entriesFetched.toInt() }}, failed $failed")
            Transfers.autoPull(applicationContext)
            Result.success()
        } catch (e: Exception) {
            Log.w("SZ.Work", "sync failed: ${e.javaClass.simpleName}: ${e.message}")
            if (runAttemptCount < 5) Result.retry() else Result.failure()
        }
    }
}

/** Every 3 h: catch up on anything missed, reconcile deletes, re-arm the trigger. */
class SafetyNetWorker(ctx: Context, params: WorkerParameters) : CoroutineWorker(ctx, params) {
    override suspend fun doWork(): Result {
        val sz = Core.get() ?: return Result.success()
        try {
            MediaScanner.scan(applicationContext, sz)
            MediaScanner.reconcile(applicationContext, sz)
            MediaScanner.hashPending(applicationContext, sz)
            if (sz.isSignedIn()) sz.syncAll()
            // Share-sheet copies of entries that are gone or expired (M5).
            val pruned = sz.pruneSharedCopies()
            if (pruned > 0u) Log.i("SZ.Work", "removed $pruned old share copies")
        } catch (e: Exception) {
            Log.w("SZ.Work", "safety net failed: ${e.javaClass.simpleName}")
        } finally {
            Work.armIndex(applicationContext)
        }
        return Result.success()
    }
}
