package dev.sharezone

import android.app.Application
import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.sharezone_ffi.MeRecord
import uniffi.sharezone_ffi.PairingRecord
import uniffi.sharezone_ffi.PhraseQuestion
import uniffi.sharezone_ffi.Phase
import uniffi.sharezone_ffi.SendingRecord
import uniffi.sharezone_ffi.ShareZone
import uniffi.sharezone_ffi.Stage
import uniffi.sharezone_ffi.SzException
import uniffi.sharezone_ffi.TransferRecord
import uniffi.sharezone_ffi.ZoneRecord
import java.io.File
import java.util.UUID

class ShareZoneApp : Application() {
    override fun onCreate() {
        super.onCreate()
        Look.init(this)
        Notes.channels(this)
        Core.init(this)
    }
}

fun Throwable.explain(): String = when (this) {
    is SzException.Unreachable -> msg
    is SzException.Other -> msg
    else -> message ?: javaClass.simpleName
}

/**
 * Process-wide access to the Rust core, and what it knows, for screens and services alike. Its
 * data is in `files/zones`. What the app with accounts left behind (`state.db`, `shared`) is
 * neither read nor deleted.
 */
object Core {
    sealed interface State {
        data object Opening : State
        data class Open(val sz: ShareZone) : State
        data class Failed(val why: String) : State
    }

    private const val TAG = "SZ.Core"
    const val PREFS = "sharezone"
    private lateinit var app: Context
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    /** Transfers and invitations are numbered anew in each process; a notification may be older. */
    val run: String = UUID.randomUUID().toString()

    val state = MutableStateFlow<State>(State.Opening)
    /** Null before the first start is done. */
    val me = MutableStateFlow<MeRecord?>(null)
    val zones = MutableStateFlow<List<ZoneRecord>>(emptyList())
    val broken = MutableStateFlow<List<String>>(emptyList())
    val phrases = MutableStateFlow<List<PhraseQuestion>>(emptyList())
    /** Counts up when files, zones or people changed. */
    val news = MutableStateFlow(0L)
    val transfers = MutableStateFlow<List<TransferRecord>>(emptyList())
    val sending = MutableStateFlow<List<SendingRecord>>(emptyList())
    val pairings = MutableStateFlow<List<PairingRecord>>(emptyList())
    private val opening = Mutex()
    private var listening: Job? = null

    fun folder(ctx: Context) = File(ctx.filesDir, "zones")

    fun init(ctx: Context) {
        app = ctx.applicationContext
        forgetAccount()
        Awake.watchNetwork(app)
        scope.launch { open() }
    }

    /** The app with accounts had one push address, which its server may go on using. */
    private fun forgetAccount() {
        val prefs = app.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        if (!prefs.contains("server") && !prefs.contains("push_ready")) return
        Push.forgetOld(app)
        prefs.edit().remove("server").remove("push_ready").apply()
    }

    /** Also for another try after it failed. */
    suspend fun open() = opening.withLock {
        if (state.value is State.Open) return@withLock
        state.value = State.Opening
        try {
            val incoming = File(folder(app), "incoming")
            // What's in there apart from unfinished downloads was cut off while being saved.
            incoming.listFiles()?.filter { it.isFile }?.forEach { it.delete() }
            incoming.mkdirs()
            val sz = ShareZone.open(folder(app).path, incoming.path, KeystoreSeedWrapper(), Handset(app))
            listen(sz)
            state.value = State.Open(sz)
            if (sz.me() != null) Work.armAll(app)
        } catch (e: Exception) {
            Log.e(TAG, "opening failed: ${e.javaClass.simpleName}")
            state.value = State.Failed(e.explain())
        }
    }

    /** Waits until it's open; null if that doesn't work, or nobody has introduced themselves yet. */
    suspend fun get(): ShareZone? = opened()?.takeIf { it.me() != null }

    suspend fun opened(): ShareZone? = (state.first { it != State.Opening } as? State.Open)?.sz

    /** Without waiting. */
    fun now(): ShareZone? = (state.value as? State.Open)?.sz

    /** Look anew; also after something that isn't told as news. */
    @Synchronized
    fun lists(sz: ShareZone) {
        me.value = sz.me()
        zones.value = sz.zones()
        broken.value = sz.broken()
        phrases.value = sz.phraseQuestions()
        news.update { it + 1 }
    }

    private fun moves(sz: ShareZone) {
        transfers.value = sz.transfers()
        sending.value = sz.sending()
        pairings.value = sz.pairings()
        active.value = transfers.value.any { it.phase !is Phase.Failed } || sending.value.isNotEmpty() ||
            pairings.value.any { it.stage !is Stage.Failed && it.stage !is Stage.Done }
        Notes.show(app)
    }

    private fun listen(sz: ShareZone) {
        lists(sz)
        listening?.cancel()
        listening = scope.launch {
            launch {
                while (true) {
                    sz.waitNews()
                    lists(sz)
                    Push.arrange(app)
                    delay(300) // the rest of it comes together with the next look
                }
            }
            launch {
                while (true) {
                    sz.waitProgress()
                    moves(sz)
                    delay(200)
                }
            }
            launch { while (true) Notes.happened(app, sz.waitEvent() ?: break) }
            launch { Awake.follow(sz) }
            launch {
                active.collect { if (it) TransferService.start(app, TransferService.WATCH) }
            }
        }
    }

    /** Something is going on that must not end because the app is out of sight. */
    val active = MutableStateFlow(false)

    /**
     * Take this phone out of all zones and remove ShareZone's data from it. If the others can't
     * be told, only with [anyway]: otherwise that throws, and everything is as before.
     */
    suspend fun startOver(anyway: Boolean) {
        val sz = now() ?: return
        try {
            sz.leaveAll()
        } catch (e: SzException) {
            if (!anyway) throw e
        }
        opening.withLock {
            Presence.set(app, false)
            Work.disarm(app)
            Push.forgetAll(app)
            listening?.cancel()
            sz.shutDown()
            state.value = State.Opening
            // Someone may still hold on to the old one: then that has nowhere to write to.
            folder(app).deleteRecursively()
            app.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().clear().apply()
            me.value = null
            zones.value = emptyList()
            transfers.value = emptyList()
            sending.value = emptyList()
            pairings.value = emptyList()
            active.value = false
        }
        open()
    }
}

/**
 * When this phone is connected: as long as someone needs it. Otherwise the others know that it's
 * away, and wake it by push if they want something.
 */
object Awake {
    private enum class Now { Asleep, Awake, Leaving }

    private val holds = MutableStateFlow<Set<String>>(emptySet())
    private val now = MutableStateFlow(Now.Asleep)

    fun hold(why: String) = holds.update { it + why }

    fun release(why: String) = holds.update { it - why }

    /** For work in the background: returns once the goodbye is said, as Android may stop the app after that. */
    suspend fun <T> during(why: String, block: suspend () -> T): T {
        hold(why)
        try {
            return block()
        } finally {
            release(why)
            withContext(NonCancellable) {
                withTimeoutOrNull(12_000) { combine(now, holds) { n, h -> n == Now.Asleep || h.isNotEmpty() }.first { it } }
            }
        }
    }

    /** Runs as long as [sz] is in use. */
    suspend fun follow(sz: ShareZone) {
        now.value = Now.Asleep
        holds.collectLatest { h ->
            if (h.isNotEmpty()) {
                if (now.value == Now.Awake) return@collectLatest
                sz.wake()
                now.value = Now.Awake
            } else if (now.value != Now.Asleep) {
                delay(1500) // the next one may follow right away, e.g. when the screen turns
                now.value = Now.Leaving
                sz.sleep()
                now.value = Now.Asleep
            }
        }
    }

    /** Rust isn't told by Android when the network changes. */
    fun watchNetwork(ctx: Context) {
        var last: Network? = null
        ctx.getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                val changed = last != null && last != network
                last = network
                if (changed && now.value == Now.Awake) Core.scope.launch { Core.now()?.wake() }
            }
        })
    }
}
