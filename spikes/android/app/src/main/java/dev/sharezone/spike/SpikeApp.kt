package dev.sharezone.spike

import android.app.Application
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.util.Log
import java.io.File
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/** JNI entry point implemented in Rust (sz-ffi): initialises ndk-context for netdev/iroh. */
object RustContext {
    external fun init(context: Context)
}

class SpikeApp : Application() {
    override fun onCreate() {
        super.onCreate()
        L.init(this)
        val t0 = System.nanoTime()
        System.loadLibrary("sz_ffi")
        RustContext.init(this)
        L.log("app: loaded libsz_ffi + ndk-context in ${(System.nanoTime() - t0) / 1_000_000} ms")
        getSystemService(NotificationManager::class.java).apply {
            createNotificationChannel(NotificationChannel(CH_TRANSFER, "Transfers", NotificationManager.IMPORTANCE_LOW))
            createNotificationChannel(NotificationChannel(CH_ASK, "Requests", NotificationManager.IMPORTANCE_HIGH))
        }
    }

    companion object {
        const val CH_TRANSFER = "transfer"
        const val CH_ASK = "ask"
    }
}

/** Logs to logcat (tag SZSPIKE) and to files/spike.log so results survive process death. */
object L {
    private lateinit var file: File
    private val fmt = SimpleDateFormat("HH:mm:ss.SSS", Locale.US)
    var listener: ((String) -> Unit)? = null

    fun init(ctx: Context) { file = File(ctx.filesDir, "spike.log") }

    @Synchronized
    fun log(msg: String) {
        val line = "${fmt.format(Date())} [${Thread.currentThread().name}] $msg"
        Log.i("SZSPIKE", line)
        runCatching { file.appendText(line + "\n") }
        listener?.invoke(line)
    }

    fun tail(n: Int = 200): String = runCatching { file.readLines().takeLast(n).joinToString("\n") }.getOrDefault("")
}
