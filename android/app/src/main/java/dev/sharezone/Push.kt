package dev.sharezone

import android.content.Context
import android.os.SystemClock
import android.util.Log
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.INSTANCE_DEFAULT
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.UnifiedPush
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage
import uniffi.sharezone_ffi.PushState
import uniffi.sharezone_ffi.ZoneRecord
import java.util.concurrent.ConcurrentHashMap

/**
 * Being woken (docs/ACCOUNTLESS.md §7): each zone gets an address of its own from the UnifiedPush
 * app (ntfy), so that nobody can tell that two zones have the same phone in them. The zone's id is
 * the name of the registration.
 */
object Push {
    private const val TAG = "SZ.Push"
    private const val ZONES = "push_zones"
    private const val PROBLEM = "push_problem"
    private const val AGAIN_MS = 3600_000L

    /** When an address was last asked for, in this process. */
    private val asked = ConcurrentHashMap<String, Long>()

    enum class State { NoApp, NoZone, Waiting, Ready }

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(Core.PREFS, Context.MODE_PRIVATE)

    /** What has to happen for [zones], given the zones that were [registered]: first to give up, then to ask for. */
    fun plan(zones: List<ZoneRecord>, registered: Set<String>, asked: (String) -> Boolean): Pair<Set<String>, Set<String>> {
        val wanted = zones.filter { it.isIn && !it.leaving }
        val fresh = wanted.filter { !asked(it.id) }.map { it.id }.toSet()
        // Without giving up the old one first, there would be no new one.
        val outdated = wanted.filter { it.push == PushState.OUTDATED && it.id in fresh }.map { it.id }.toSet()
        return (registered - wanted.map { it.id }.toSet()) + (outdated intersect registered) to fresh
    }

    /**
     * An address for each zone, a new one where someone who knows it has left, and none for zones
     * that are gone. Each start asks again, as UnifiedPush recommends: that changes nothing unless
     * the push app forgot about it.
     */
    @Synchronized
    fun arrange(ctx: Context) {
        val zones = Core.zones.value
        val known = prefs(ctx).getStringSet(ZONES, emptySet()).orEmpty()
        // A list that's empty because of a problem means nothing.
        if (Core.broken.value.isNotEmpty() || zones.isEmpty() && known.isEmpty()) return
        val now = SystemClock.elapsedRealtime()
        val (gone, wanted) = plan(zones, known) { id -> asked[id]?.let { now - it < AGAIN_MS } == true }
        gone.forEach { UnifiedPush.unregister(ctx, it) }
        if (wanted.isNotEmpty() && UnifiedPush.getDistributors(ctx).isNotEmpty()) {
            // Giving up the last address also forgets which app it came from.
            UnifiedPush.tryUseCurrentOrDefaultDistributor(ctx) { ok -> if (ok) wanted.forEach { UnifiedPush.register(ctx, it) } }
            wanted.forEach { asked[it] = now }
        }
        val next = zones.filter { it.isIn && !it.leaving }.map { it.id }.toSet()
        if (next != known) prefs(ctx).edit().putStringSet(ZONES, next).apply()
    }

    /** The user wants to try it again. */
    fun again(ctx: Context) {
        asked.clear()
        prefs(ctx).edit().remove(PROBLEM).apply()
        arrange(ctx)
    }

    /** The registration of the app with accounts. */
    fun forgetOld(ctx: Context) {
        runCatching { UnifiedPush.unregister(ctx, INSTANCE_DEFAULT) }.onFailure { Log.w(TAG, "old registration: ${it.javaClass.simpleName}") }
    }

    fun forgetAll(ctx: Context) {
        prefs(ctx).getStringSet(ZONES, emptySet()).orEmpty().forEach { runCatching { UnifiedPush.unregister(ctx, it) } }
        asked.clear()
    }

    fun problem(ctx: Context, why: String?) = prefs(ctx).edit().putString(PROBLEM, why).apply()

    fun state(ctx: Context, zones: List<ZoneRecord> = Core.zones.value): State {
        val wanted = zones.filter { it.isIn && !it.leaving }
        return when {
            UnifiedPush.getDistributors(ctx).isEmpty() -> State.NoApp
            wanted.isEmpty() -> State.NoZone
            wanted.any { it.push == PushState.NONE } -> State.Waiting
            else -> State.Ready
        }
    }

    /** What the settings show about it. */
    fun status(ctx: Context): String {
        val app = appName(ctx, UnifiedPush.getAckDistributor(ctx) ?: UnifiedPush.getSavedDistributor(ctx) ?: UnifiedPush.getDistributors(ctx).firstOrNull())
        return when (state(ctx)) {
            State.NoApp -> "No push app installed: others only reach this phone while ShareZone is open. Install ntfy to fix that."
            State.NoZone -> "$app will wake this phone when someone wants a file, as soon as you're in a zone."
            State.Waiting -> prefs(ctx).getString(PROBLEM, null)?.let { "$app can't wake this phone: $it" } ?: "Waiting for $app."
            State.Ready -> "$app wakes this phone when someone wants a file."
        }
    }

    fun appName(ctx: Context, pkg: String?): String = pkg?.let {
        runCatching { ctx.packageManager.getApplicationLabel(ctx.packageManager.getApplicationInfo(it, 0)).toString() }.getOrDefault(it)
    } ?: "The push app"
}

/** What the UnifiedPush app delivers. `instance` is the zone. */
class SzPushService : PushService() {
    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        val keys = endpoint.pubKeySet ?: return Push.problem(this, "it doesn't encrypt")
        val ctx = applicationContext
        Core.scope.launch {
            val sz = Core.get()?.takeIf { sz -> sz.zones().any { it.id == instance } } ?: return@launch
            try {
                Awake.during("push address") { sz.setPush(instance, endpoint.url, keys.pubKey, keys.auth) }
                Push.problem(ctx, null)
            } catch (e: Exception) {
                Push.problem(ctx, "its address isn't one that others can use")
                Log.w("SZ.Push", "the address was refused: ${e.javaClass.simpleName}")
            }
        }
    }

    /** Usually someone in the zone who wants a file and doesn't find this phone. */
    override fun onMessage(message: PushMessage, instance: String) {
        if (!message.decrypted) return
        val ctx = applicationContext
        Core.scope.launch {
            val sz = Core.get() ?: return@launch
            if (sz.knocked(message.content) == null) return@launch
            // Even if Android refuses the service: there may be enough time.
            Awake.hold("knock")
            try {
                if (!TransferService.start(ctx, TransferService.KNOCK)) Notes.tapToGoOnline(ctx)
                delay(TransferService.KNOCK_MS)
            } finally {
                Awake.release("knock")
            }
        }
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        Push.problem(this, "it refused (${reason.name.lowercase().replace('_', ' ')})")
    }

    override fun onUnregistered(instance: String) {
        Core.scope.launch {
            val sz = Core.get()?.takeIf { sz -> sz.zones().any { it.id == instance } } ?: return@launch
            runCatching { Awake.during("push address") { sz.clearPush(instance) } }
        }
    }
}
