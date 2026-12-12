package dev.sharezone.spike

import android.content.ContentUris
import android.content.Context
import android.os.Environment
import android.provider.MediaStore
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import java.time.Duration

object SpikeC {
    /** What can this app see of Download/ (other apps' files), with the current permission state? */
    fun report(ctx: Context) {
        val cr = ctx.contentResolver
        L.log("C: isExternalStorageManager=${Environment.isExternalStorageManager()}")
        val proj = arrayOf(
            MediaStore.MediaColumns._ID, MediaStore.MediaColumns.DISPLAY_NAME, MediaStore.MediaColumns.MIME_TYPE,
            MediaStore.MediaColumns.OWNER_PACKAGE_NAME, MediaStore.MediaColumns.RELATIVE_PATH,
        )
        val files = MediaStore.Files.getContentUri("external")
        cr.query(files, proj, "${MediaStore.MediaColumns.RELATIVE_PATH} LIKE ?", arrayOf("Download/%"), null)?.use { c ->
            L.log("C: MediaStore.Files under Download/: ${c.count} rows")
            while (c.moveToNext()) {
                L.log("C:   ${c.getString(1)} | ${c.getString(2)} | owner=${c.getString(3)} | ${c.getString(4)}")
            }
        } ?: L.log("C: MediaStore.Files query returned null")
        cr.query(MediaStore.Downloads.EXTERNAL_CONTENT_URI, proj, null, null, null)?.use { c ->
            L.log("C: MediaStore.Downloads: ${c.count} rows")
        }
        val dir = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
        val listed = dir.listFiles()
        L.log("C: java.io.File listFiles(Download) = ${listed?.map { it.name } ?: "null (denied)"}")
        val img = cr.query(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, arrayOf(MediaStore.MediaColumns._ID), null, null, null)?.use { it.count }
        val vid = cr.query(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, arrayOf(MediaStore.MediaColumns._ID), null, null, null)?.use { it.count }
        L.log("C: images=$img videos=$vid version=${MediaStore.getVersion(ctx)} gen=${MediaStore.getGeneration(ctx, MediaStore.VOLUME_EXTERNAL_PRIMARY)}")
    }
}

/** C2: system-held content-URI trigger; logs latency for each new image/video, then re-arms itself. */
class MediaIndexWorker(ctx: Context, params: WorkerParameters) : CoroutineWorker(ctx, params) {
    override suspend fun doWork(): Result {
        val now = System.currentTimeMillis()
        val prefs = applicationContext.getSharedPreferences("idx", Context.MODE_PRIVATE)
        val vol = MediaStore.VOLUME_EXTERNAL_PRIMARY
        val lastGen = prefs.getLong("gen", MediaStore.getGeneration(applicationContext, vol) - 1)
        L.log("C2: worker fired; triggeredUris=${triggeredContentUris.size} lastGen=$lastGen")
        val proj = arrayOf(
            MediaStore.MediaColumns._ID, MediaStore.MediaColumns.DISPLAY_NAME, MediaStore.MediaColumns.RELATIVE_PATH,
            MediaStore.MediaColumns.GENERATION_ADDED, MediaStore.MediaColumns.DATE_ADDED,
        )
        var maxGen = lastGen
        applicationContext.contentResolver.query(
            MediaStore.Files.getContentUri(vol), proj,
            "${MediaStore.MediaColumns.GENERATION_ADDED} > ? AND ${MediaStore.Files.FileColumns.MEDIA_TYPE} IN (1,3)",
            arrayOf(lastGen.toString()), null,
        )?.use { c ->
            while (c.moveToNext()) {
                val g = c.getLong(3); if (g > maxGen) maxGen = g
                val lagS = now / 1000 - c.getLong(4)
                L.log("C2:   new ${c.getString(1)} in ${c.getString(2)} gen=$g detected ~${lagS}s after DATE_ADDED (uri ${ContentUris.withAppendedId(MediaStore.Files.getContentUri(vol), c.getLong(0))})")
            }
        }
        prefs.edit().putLong("gen", maxGen).apply()
        enqueue(applicationContext)
        return Result.success()
    }

    companion object {
        fun enqueue(ctx: Context) {
            val c = Constraints.Builder()
                .addContentUriTrigger(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, true)
                .addContentUriTrigger(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, true)
                .setTriggerContentUpdateDelay(Duration.ofSeconds(1))
                .setTriggerContentMaxDelay(Duration.ofSeconds(5))
                .build()
            val req = OneTimeWorkRequestBuilder<MediaIndexWorker>().setConstraints(c).build()
            WorkManager.getInstance(ctx).enqueueUniqueWork("media-index", ExistingWorkPolicy.APPEND_OR_REPLACE, req)
        }
    }
}

