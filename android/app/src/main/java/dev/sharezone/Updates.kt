package dev.sharezone

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.core.content.FileProvider
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest

/// Updates from the GitHub release (DESIGN.md §13). A download is kept only when its SHA256
/// matches SHA256SUMS of the same release. Installing always goes through the system
/// installer, which asks the user; nothing is installed silently.
object Updates {
    const val API = "https://api.github.com"
    const val REPO = "FlanderDev-NSFW/ShareZone"
    private const val MAX_APK = 300L * 1024 * 1024

    data class Release(val version: String, val apkName: String, val apkUrl: String, val sumsUrl: String)

    /// The newest release, or null when it isn't newer than `current` (or there is none).
    fun latest(current: String, api: String = API, repo: String = REPO): Release? {
        val json = JSONObject(get("$api/repos/$repo/releases/latest", max = 1L shl 20, accept = "application/vnd.github+json").decodeToString())
        val tag = json.getString("tag_name")
        val version = tag.removePrefix("v")
        if (!isNewer(version, current)) return null
        val assets = json.getJSONArray("assets")
        val urls = (0 until assets.length()).map { assets.getJSONObject(it) }.associate { it.getString("name") to it.getString("browser_download_url") }
        val apkName = "ShareZone-$version.apk"
        return Release(
            version = version,
            apkName = apkName,
            apkUrl = urls[apkName] ?: throw IllegalStateException("the release has no $apkName"),
            sumsUrl = urls["SHA256SUMS"] ?: throw IllegalStateException("the release has no SHA256SUMS"),
        )
    }

    /// Download the APK into `dir` and verify it. Returns the file, or throws (and keeps nothing).
    fun download(release: Release, dir: File): File {
        val expected = parseSums(get(release.sumsUrl, max = 1L shl 20).decodeToString())[release.apkName]
            ?: throw IllegalStateException("SHA256SUMS doesn't list ${release.apkName}")
        dir.mkdirs()
        val bytes = get(release.apkUrl, max = MAX_APK)
        if (sha256(bytes) != expected) throw IllegalStateException("the download doesn't match SHA256SUMS; it was not kept")
        val file = File(dir, release.apkName)
        file.writeBytes(bytes)
        dir.listFiles()?.filter { it != file && it.name.endsWith(".apk") }?.forEach { it.delete() }
        return file
    }

    /// Hand the APK to the system installer. Asks for the "install unknown apps" permission first
    /// when it isn't granted; returns false in that case so the caller can say so.
    fun install(context: Context, apk: File): Boolean {
        if (!context.packageManager.canRequestPackageInstalls()) {
            context.startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${context.packageName}")).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            return false
        }
        val uri = FileProvider.getUriForFile(context, "${context.packageName}.updates", apk)
        val intent = Intent(Intent.ACTION_VIEW)
            .setDataAndType(uri, "application/vnd.android.package-archive")
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        context.startActivity(intent)
        return true
    }

    /// True when `candidate` is a newer dotted version than `current` (numbers compared as numbers).
    fun isNewer(candidate: String, current: String): Boolean {
        val a = parts(candidate)
        val b = parts(current)
        for (i in 0 until maxOf(a.size, b.size)) {
            val x = a.getOrElse(i) { 0 }
            val y = b.getOrElse(i) { 0 }
            if (x != y) return x > y
        }
        return false
    }

    private fun parts(v: String): List<Int> = v.substringBefore('-').split('.').map { it.toIntOrNull() ?: 0 }

    /// Parse `sha256sum` output: `<hex>  <name>`; a leading `*` on the name is allowed.
    fun parseSums(text: String): Map<String, String> = text.lines().mapNotNull { line ->
        val parts = line.trim().split(Regex("\\s+"), limit = 2)
        if (parts.size != 2) return@mapNotNull null
        val hash = parts[0]
        if (hash.length != 64 || !hash.all { it.isDigit() || it.lowercaseChar() in 'a'..'f' }) return@mapNotNull null
        parts[1].removePrefix("*") to hash.lowercase()
    }.toMap()

    fun sha256(bytes: ByteArray): String = MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

    private fun get(url: String, max: Long, accept: String? = null): ByteArray {
        val conn = URL(url).openConnection() as HttpURLConnection
        conn.connectTimeout = 15_000
        conn.readTimeout = 60_000
        conn.setRequestProperty("User-Agent", "ShareZone-Android")
        accept?.let { conn.setRequestProperty("Accept", it) }
        try {
            if (conn.responseCode != 200) throw IllegalStateException("the release service answered ${conn.responseCode}")
            val out = java.io.ByteArrayOutputStream()
            conn.inputStream.use { input ->
                val buf = ByteArray(64 * 1024)
                while (true) {
                    val n = input.read(buf)
                    if (n < 0) break
                    if (out.size() + n > max) throw IllegalStateException("the download is larger than expected")
                    out.write(buf, 0, n)
                }
            }
            return out.toByteArray()
        } finally {
            conn.disconnect()
        }
    }
}
