package dev.sharezone

import android.app.Application
import android.content.Context
import android.util.Log
import uniffi.sharezone_ffi.ShareZone
import java.io.File

/** Process-wide access to the Rust core. Its state lives in `files/state.db`, tied to one server. */
class ShareZoneApp : Application() {
    override fun onCreate() {
        super.onCreate()
        Look.init(this)
        Transfers.channels(this)
        Core.init(this)
        if (Core.get() != null) Work.armAll(this)
    }
}

object Core {
    private const val TAG = "ShareZone"
    private const val PREFS = "sharezone"
    private lateinit var app: Context
    @Volatile private var instance: ShareZone? = null

    fun init(ctx: Context) {
        app = ctx.applicationContext
        server()?.let { runCatching { open(it) }.onFailure { Log.e(TAG, "opening core failed", it) } }
    }

    fun server(): String? = app.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString("server", null)

    fun get(): ShareZone? = instance

    fun require(): ShareZone = instance ?: error("not set up")

    /** Open the core for [server]. Switching servers starts over with a fresh device identity. */
    @Synchronized
    fun open(server: String): ShareZone {
        val url = server.trim().trimEnd('/')
        val prefs = app.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val db = File(app.filesDir, "state.db")
        if (prefs.getString("server", null) != url) {
            instance?.destroy()
            instance = null
            listOf("", "-wal", "-shm").forEach { File(db.path + it).delete() }
        }
        instance?.let { return it }
        val sz = ShareZone.open(db.path, url, KeystoreSeedWrapper())
        // Received files wait here until they are moved into Download/ShareZone (Transfers.kt).
        sz.startTransfers(File(app.filesDir, "incoming").path, Transfers.opener(app))
        prefs.edit().putString("server", url).apply()
        instance = sz
        return sz
    }

    /** Forget everything (sign out of this server on this device). */
    @Synchronized
    fun reset() {
        instance?.destroy()
        instance = null
        val db = File(app.filesDir, "state.db")
        listOf("", "-wal", "-shm").forEach { File(db.path + it).delete() }
        File(app.filesDir, "shared").deleteRecursively()
        File(app.filesDir, "incoming").deleteRecursively()
        app.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().clear().apply()
    }
}
