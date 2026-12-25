package dev.sharezone

import android.Manifest
import android.content.ContentUris
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.util.Log
import android.util.Size
import uniffi.sharezone_ffi.DetectedRecord
import uniffi.sharezone_ffi.ShareZone
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import java.io.ByteArrayOutputStream

/**
 * Finds new files in MediaStore and feeds them into the core's local index (DESIGN.md §7.2).
 *
 * - Cursor: `GENERATION_MODIFIED` per volume (API 30+). `GENERATION_ADDED` would miss pending
 *   items such as screenshots, which are published after insertion (found in M0). API 29 falls
 *   back to `DATE_ADDED` seconds.
 * - First run (or a MediaStore version change) only records the current position: existing
 *   files are not shared, only ones created from then on.
 * - Only `IS_PENDING = 0`, untrashed rows. Edits of indexed files are ignored by the core.
 *
 * Privacy: never log file names or paths from the user's library, only counts.
 */
object MediaScanner {
    private const val TAG = "SZ.Media"
    private const val TYPE_IMAGE = MediaStore.Files.FileColumns.MEDIA_TYPE_IMAGE
    private const val TYPE_VIDEO = MediaStore.Files.FileColumns.MEDIA_TYPE_VIDEO

    data class Access(val media: Boolean, val partial: Boolean, val allFiles: Boolean)

    fun access(ctx: Context): Access {
        fun has(p: String) = ctx.checkSelfPermission(p) == PackageManager.PERMISSION_GRANTED
        val full = if (Build.VERSION.SDK_INT >= 33) has(Manifest.permission.READ_MEDIA_IMAGES) && has(Manifest.permission.READ_MEDIA_VIDEO)
        else has(Manifest.permission.READ_EXTERNAL_STORAGE)
        val partial = !full && Build.VERSION.SDK_INT >= 34 && has(Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED)
        val allFiles = Build.VERSION.SDK_INT >= 30 && Environment.isExternalStorageManager()
        return Access(full, partial, allFiles)
    }

    private val sharing = Mutex()

    /** Look for new files and tell the zones; with [gone], also for deleted ones. */
    suspend fun share(ctx: Context, sz: ShareZone, gone: Boolean = false) = sharing.withLock {
        scan(ctx, sz)
        if (gone) reconcile(ctx, sz)
        hashPending(ctx, sz)
        val n = sz.publish()
        if (n > 0u) Log.i(TAG, "shared $n file(s)")
    }

    private fun volumes(ctx: Context): Set<String> = MediaStore.getExternalVolumeNames(ctx)

    /** Selection for the rows ShareZone indexes: images and videos, plus downloads with All files access. */
    private fun scope(allFiles: Boolean): String {
        val media = "${MediaStore.Files.FileColumns.MEDIA_TYPE} IN ($TYPE_IMAGE, $TYPE_VIDEO)"
        val base = if (allFiles) "($media OR ${MediaStore.MediaColumns.RELATIVE_PATH} LIKE 'Download/%')" else media
        // Files received from other devices are theirs, not new files of this one.
        val notReceived = "${MediaStore.MediaColumns.RELATIVE_PATH} NOT LIKE '${Files.RECEIVED_DIR}/%'"
        return "$base AND $notReceived AND ${MediaStore.MediaColumns.IS_PENDING} = 0" +
            if (Build.VERSION.SDK_INT >= 30) " AND ${MediaStore.MediaColumns.IS_TRASHED} = 0" else ""
    }

    private fun kindOf(mediaType: Int, relPath: String): String {
        val p = relPath.lowercase()
        return when {
            p.startsWith("download/") && mediaType != TYPE_IMAGE && mediaType != TYPE_VIDEO -> "download"
            mediaType == TYPE_IMAGE && "screenshots" in p -> "screenshot"
            mediaType == TYPE_VIDEO && ("screenrecord" in p || "screen recordings" in p || "screen_recordings" in p) -> "screen_recording"
            mediaType == TYPE_IMAGE -> "photo"
            mediaType == TYPE_VIDEO -> "video"
            p.startsWith("download/") -> "download"
            else -> "other"
        }
    }

    /** A content URI the app can open again for this row. */
    private fun uriFor(volume: String, id: Long, mediaType: Int): Uri = when (mediaType) {
        TYPE_IMAGE -> ContentUris.withAppendedId(MediaStore.Images.Media.getContentUri(volume), id)
        TYPE_VIDEO -> ContentUris.withAppendedId(MediaStore.Video.Media.getContentUri(volume), id)
        else -> ContentUris.withAppendedId(MediaStore.Files.getContentUri(volume), id)
    }

    private fun position(ctx: Context, volume: String): Long =
        if (Build.VERSION.SDK_INT >= 30) MediaStore.getGeneration(ctx, volume) else System.currentTimeMillis() / 1000

    /** Index rows added since the last scan. Returns how many new files were recorded. */
    fun scan(ctx: Context, sz: ShareZone): Int {
        val access = access(ctx)
        if (!access.media && !access.partial && !access.allFiles) return 0
        var added = 0
        for (vol in volumes(ctx)) {
            val version = MediaStore.getVersion(ctx, vol)
            val cursor = sz.scanCursor(vol)
            if (cursor == null || cursor.version != version) {
                // Baseline: share what's created from now on, not the existing library.
                sz.setScanCursor(vol, version, position(ctx, vol))
                continue
            }
            val genCol = if (Build.VERSION.SDK_INT >= 30) MediaStore.MediaColumns.GENERATION_MODIFIED else MediaStore.MediaColumns.DATE_ADDED
            val proj = arrayOf(
                MediaStore.MediaColumns._ID, MediaStore.MediaColumns.DISPLAY_NAME, MediaStore.MediaColumns.SIZE,
                MediaStore.MediaColumns.MIME_TYPE, MediaStore.MediaColumns.RELATIVE_PATH, MediaStore.MediaColumns.DATE_TAKEN,
                MediaStore.MediaColumns.DATE_ADDED, genCol, MediaStore.Files.FileColumns.MEDIA_TYPE,
            )
            var max = cursor.generation
            ctx.contentResolver.query(
                MediaStore.Files.getContentUri(vol), proj,
                "$genCol > ? AND ${scope(access.allFiles)}", arrayOf(cursor.generation.toString()), "$genCol ASC",
            )?.use { c ->
                while (c.moveToNext()) {
                    val id = c.getLong(0)
                    val gen = c.getLong(7)
                    if (gen > max) max = gen
                    val mediaType = c.getInt(8)
                    val rel = c.getString(4) ?: ""
                    val r = sz.recordDetected(
                        DetectedRecord(
                            volume = vol,
                            mediaId = id,
                            uri = uriFor(vol, id, mediaType).toString(),
                            name = c.getString(1) ?: "file",
                            size = c.getLong(2).toULong(),
                            mime = c.getString(3) ?: "application/octet-stream",
                            kind = kindOf(mediaType, rel),
                            takenAt = if (c.isNull(5)) null else c.getLong(5),
                            addedAt = c.getLong(6) * 1000,
                        ),
                    )
                    if (r.isNew) added++
                }
            }
            sz.setScanCursor(vol, version, max)
        }
        if (added > 0) Log.i(TAG, "indexed $added new file(s)")
        return added
    }

    /** Anything indexed that MediaStore no longer has was deleted. */
    fun reconcile(ctx: Context, sz: ShareZone): Int {
        val access = access(ctx)
        if (!access.media && !access.allFiles) return 0 // partial access can't tell deleted from hidden
        var gone = 0
        for (vol in volumes(ctx)) {
            val ids = ArrayList<Long>()
            ctx.contentResolver.query(MediaStore.Files.getContentUri(vol), arrayOf(MediaStore.MediaColumns._ID), scope(access.allFiles), null, null)
                ?.use { c -> while (c.moveToNext()) ids.add(c.getLong(0)) } ?: continue
            gone += sz.reconcileVolume(vol, ids).toInt()
        }
        if (gone > 0) Log.i(TAG, "$gone indexed file(s) deleted")
        return gone
    }

    /** Hash new files (in Rust, via a file descriptor) and make their thumbnails. */
    fun hashPending(ctx: Context, sz: ShareZone): Int {
        var n = 0
        while (true) {
            val jobs = sz.filesNeedingHash(20u)
            if (jobs.isEmpty()) break
            for (job in jobs) {
                val uri = Uri.parse(job.uri)
                thumbnail(ctx, uri)?.let { sz.setThumbnail(job.localId, it) }
                val pfd = try {
                    ctx.contentResolver.openFileDescriptor(uri, "r")
                } catch (e: Exception) {
                    null
                }
                if (pfd == null) {
                    // Gone or no longer readable: treat as deleted so it isn't retried forever.
                    val parts = uri.pathSegments
                    sz.markDeleted(uri.authority?.let { volumeOf(uri) } ?: "", parts.lastOrNull()?.toLongOrNull() ?: -1)
                    continue
                }
                sz.setHashFromFd(job.localId, pfd.detachFd())
                n++
            }
        }
        return n
    }

    private fun volumeOf(uri: Uri): String = uri.pathSegments.firstOrNull() ?: ""

    /** WebP thumbnail around 8–20 KB, or null if the file has none. */
    fun thumbnail(ctx: Context, uri: Uri): ByteArray? = try {
        val bmp = ctx.contentResolver.loadThumbnail(uri, Size(320, 320), null)
        compress(bmp)
    } catch (e: Exception) {
        null
    }

    fun compress(bmp: Bitmap): ByteArray {
        var q = 60
        var b = bmp
        while (true) {
            val out = ByteArrayOutputStream()
            b.compress(Bitmap.CompressFormat.WEBP_LOSSY, q, out)
            if (out.size() <= 20_000 || q <= 25) return out.toByteArray()
            q -= 15
            if (q <= 30 && b.width > 200) b = Bitmap.createScaledBitmap(b, b.width * 2 / 3, b.height * 2 / 3, true)
        }
    }
}
