package dev.sharezone.spike

import android.app.Activity
import android.os.Bundle
import android.widget.ScrollView
import android.widget.TextView
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import org.unifiedpush.android.connector.UnifiedPush

/**
 * Drive spikes via adb:
 *   am start -n dev.sharezone.spike/.MainActivity --es cmd b        (UniFFI + iroh in-process)
 *   am start -n dev.sharezone.spike/.MainActivity --es cmd c        (MediaStore / Downloads visibility)
 *   am start -n dev.sharezone.spike/.MainActivity --es cmd c-arm    (arm content-URI trigger worker)
 *   am start -n dev.sharezone.spike/.MainActivity --es cmd d-reg    (UnifiedPush register with ntfy)
 */
class MainActivity : Activity() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
    private lateinit var tv: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        tv = TextView(this).apply { textSize = 11f; setPadding(24, 48, 24, 24); setTextIsSelectable(true) }
        setContentView(ScrollView(this).apply { addView(tv) })
        tv.text = L.tail()
        L.listener = { line -> runOnUiThread { tv.append("\n" + line) } }
        handle(intent?.getStringExtra("cmd"))
    }

    override fun onNewIntent(intent: android.content.Intent) {
        super.onNewIntent(intent)
        handle(intent.getStringExtra("cmd"))
    }

    override fun onDestroy() {
        L.listener = null
        super.onDestroy()
    }

    private fun handle(cmd: String?) {
        when (cmd) {
            null -> {}
            "b" -> scope.launch { SpikeB.run() }
            "c" -> scope.launch(Dispatchers.IO) { SpikeC.report(applicationContext) }
            "c-arm" -> { MediaIndexWorker.enqueue(applicationContext); L.log("C2: content-URI trigger worker armed") }
            "d-reg" -> registerPush()
            "d-unreg" -> { UnifiedPush.unregister(this); L.log("D: unregistered") }
            else -> L.log("unknown cmd $cmd")
        }
    }

    private fun registerPush() {
        val distributors = UnifiedPush.getDistributors(this)
        L.log("D: distributors installed = $distributors")
        if ("io.heckel.ntfy" in distributors) {
            UnifiedPush.saveDistributor(this, "io.heckel.ntfy")
            UnifiedPush.register(this)
            L.log("D: register() sent to io.heckel.ntfy, waiting for onNewEndpoint")
        } else {
            L.log("D: ntfy distributor not found")
        }
    }
}
