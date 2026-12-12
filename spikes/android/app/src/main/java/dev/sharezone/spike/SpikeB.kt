package dev.sharezone.spike

import uniffi.sz_ffi.ProgressListener
import uniffi.sz_ffi.SpikeException
import uniffi.sz_ffi.alwaysFails
import uniffi.sz_ffi.countWithProgress
import uniffi.sz_ffi.hello
import uniffi.sz_ffi.irohProbe

const val RELAY = "https://sharezone.flander.dev"

object SpikeB {
    suspend fun run() {
        L.log("B: start (caller thread)")
        var t = System.nanoTime()
        val h = hello("Kotlin", 250uL)
        L.log("B1 async: '$h' in ${ms(t)} ms")

        t = System.nanoTime()
        val n = countWithProgress(5uL, 50uL, object : ProgressListener {
            override fun onProgress(done: ULong, total: ULong) {
                L.log("B2 callback $done/$total")
            }
        })
        L.log("B2 foreign trait: $n callbacks in ${ms(t)} ms")

        try {
            alwaysFails("expected failure")
            L.log("B3 error: NOT thrown (bad)")
        } catch (e: SpikeException) {
            L.log("B3 error: caught ${e::class.simpleName}: ${e.message}")
        }

        t = System.nanoTime()
        try {
            val p = irohProbe(RELAY, 15_000uL)
            L.log("B4 iroh in-app: id=${p.endpointId.take(12)}… relay=${p.homeRelay} bind=${p.bindMs}ms online=${p.onlineMs}ms addrs=${p.directAddrs}")
        } catch (e: Exception) {
            L.log("B4 iroh in-app FAILED: $e")
        }
        L.log("B: done in ${ms(t)} ms")
    }

    fun ms(t0: Long) = (System.nanoTime() - t0) / 1_000_000
}
