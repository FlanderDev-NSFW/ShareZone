package dev.sharezone

import android.app.Application
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.PersistableBundle
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.sharezone_ffi.FileRecord
import uniffi.sharezone_ffi.MeRecord
import uniffi.sharezone_ffi.PairingRecord
import uniffi.sharezone_ffi.Phase
import uniffi.sharezone_ffi.PrefsRecord
import uniffi.sharezone_ffi.Purpose
import uniffi.sharezone_ffi.Role
import uniffi.sharezone_ffi.ShareZone
import uniffi.sharezone_ffi.Stage
import uniffi.sharezone_ffi.SzException
import uniffi.sharezone_ffi.TransferRecord
import uniffi.sharezone_ffi.newPhrase
import uniffi.sharezone_ffi.parseLink

sealed interface Screen {
    data object Opening : Screen
    data class Broken(val why: String) : Screen
    data object Welcome : Screen
    data object Home : Screen
    /** Opening a link from someone. */
    data object Link : Screen
    data class Zone(val id: String) : Screen
    data class Invite(val zone: String) : Screen
    data class People(val zone: String) : Screen
    data class ZoneSettings(val zone: String) : Screen
    data object Settings : Screen
    data object Health : Screen
    /** Another recovery phrase, to be written down. */
    data object NewPhrase : Screen

    /** Where "Back" leads, if anywhere inside the app. */
    val back: Screen?
        get() = when (this) {
            is Zone, Link, Settings -> Home
            is Invite -> Zone(zone)
            is People -> Zone(zone)
            is ZoneSettings -> Zone(zone)
            Health, NewPhrase -> Settings
            else -> null
        }

    val ofZone: String? get() = when (this) {
        is Zone -> id
        is Invite -> zone
        is People -> zone
        is ZoneSettings -> zone
        else -> null
    }
}

enum class Way { New, OtherDevice, LostDevices }

/** The first start. Never saved anywhere: it may hold a recovery phrase. */
data class Start(
    val way: Way = Way.New,
    val name: String = "",
    val device: String = Build.MODEL,
    val words: String = "",
    val link: String = "",
    /** Set while the new phrase is shown. */
    val phrase: String? = null,
    val written: Boolean = false,
)

/** The page for opening a link. */
data class LinkForm(val link: String = "", val words: String = "", val needsWords: Boolean = false)

/** Removing all data: asking, at it, and asking again if the others can't be told. */
enum class Over { Sure, Working, Unreachable }

/** What the screens can ask for. Does nothing by itself, so that they can be tested alone. */
interface Actions {
    fun navigate(to: Screen) {}
    fun openAgain() {}
    fun edit(start: Start) {}
    fun begin() {}
    fun copyPhrase(words: String) {}
    fun setWritten(written: Boolean) {}
    fun renewPhrase() {}
    fun answerPhrase(id: String, yes: Boolean) {}
    fun edit(link: LinkForm) {}
    fun openLink() {}
    fun createZone(server: String, name: String) {}
    fun invite(zone: String, purpose: Purpose, role: Role) {}
    fun copyLink(p: PairingRecord, zoneName: String) {}
    fun shareLink(p: PairingRecord, zoneName: String) {}
    fun confirm(pairing: ULong) {}
    fun cancel(pairing: ULong) {}
    fun decide(transfer: ULong, yes: Boolean) {}
    fun rename(zone: String, name: String) {}
    fun setDays(zone: String, days: Int) {}
    fun setZoneStripGps(zone: String, on: Boolean) {}
    fun setPublish(zone: String, on: Boolean) {}
    fun setAutoPull(zone: String, on: Boolean) {}
    fun setRole(zone: String, member: String, role: Role) {}
    fun removePerson(zone: String, member: String, name: String) {}
    fun removeDevice(zone: String, device: String) {}
    fun leave(zone: String) {}
    fun forget(zone: String) {}
    fun setPrefs(p: PrefsRecord) {}
    fun askStartOver(ask: Boolean) {}
    fun startOver(anyway: Boolean) {}
    fun setUpPush() {}
    fun setPresence(on: Boolean) {}
}

fun shareText(p: PairingRecord, zoneName: String) = when (p.purpose) {
    Purpose.PERSON -> "Join my zone “$zoneName” in ShareZone: install the app and open this link in it:\n${p.link}"
    else -> p.link
}

class AppViewModel(app: Application) : AndroidViewModel(app), Actions {
    private val ctx get() = getApplication<Application>()
    private val saved get() = ctx.getSharedPreferences(Core.PREFS, Context.MODE_PRIVATE)

    private val at = MutableStateFlow<Screen>(Screen.Home)
    val screen: StateFlow<Screen> = combine(Core.state, Core.me, at, ::place).stateIn(viewModelScope, SharingStarted.Eagerly, place(Core.state.value, Core.me.value, at.value))
    val busy = MutableStateFlow(false)
    val message = MutableStateFlow<String?>(null)
    val start = MutableStateFlow(Start())
    /** Instead of a lost recovery phrase, while it's shown. */
    val renewal = MutableStateFlow<Start?>(null)
    val link = MutableStateFlow(LinkForm())
    val files = MutableStateFlow<List<FileRecord>>(emptyList())
    /** The file open in the gallery. */
    val viewing = MutableStateFlow<String?>(null)
    val fileActions = FileActions(download = ::download, stop = { Core.now()?.stop(it.id) }, open = ::open, share = ::send, unshare = ::unshare)
    val access = MutableStateFlow(MediaScanner.access(app))
    val prefs = MutableStateFlow<PrefsRecord?>(null)
    val pushStatus = MutableStateFlow("")
    val health = MutableStateFlow<Health.State?>(null)
    val over = MutableStateFlow<Over?>(null)
    /** For the next zone: where the last one is. */
    val server = MutableStateFlow(saved.getString(SERVER, null).orEmpty())
    private val failed = mutableSetOf<ULong>()

    private fun place(state: Core.State, me: MeRecord?, at: Screen): Screen = when {
        state is Core.State.Failed -> Screen.Broken(state.why)
        state !is Core.State.Open -> Screen.Opening
        me == null -> Screen.Welcome
        else -> at
    }

    init {
        viewModelScope.launch(Dispatchers.IO) {
            combine(screen, Core.news) { s, _ -> s.ofZone }.collectLatest { zone ->
                files.value = zone?.let { z -> Core.now()?.let { runCatching { it.files(z) }.getOrNull() } } ?: emptyList()
                // One's own data was removed, or the zone was left.
                if (zone != null && Core.zones.value.none { it.id == zone }) navigate(Screen.Home)
            }
        }
        viewModelScope.launch { Core.pairings.collect(::settle) }
        viewModelScope.launch {
            Core.transfers.collect { all ->
                all.forEach { t -> (t.phase as? Phase.Failed)?.let { if (failed.add(t.id)) message.value = "Couldn't get ${t.name}: ${it.why}" } }
            }
        }
        viewModelScope.launch { combine(Core.zones, Core.state) { _, _ -> }.collect { look() } }
    }

    /** What depends on settings outside of the app. */
    private fun look() {
        access.value = MediaScanner.access(ctx)
        health.value = Health.check(ctx)
        pushStatus.value = Push.status(ctx)
        prefs.value = Core.now()?.prefs()
    }

    /** Run [block] off the main thread with a busy indicator; errors become a message. */
    private fun task(block: suspend (ShareZone) -> Unit) {
        val sz = Core.now() ?: return
        viewModelScope.launch {
            busy.value = true
            try {
                withContext(Dispatchers.IO) { block(sz) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                message.value = e.explain()
            } finally {
                busy.value = false
            }
        }
    }

    override fun navigate(to: Screen) {
        viewing.value = null
        renewal.value = if (to == Screen.NewPhrase) Start(phrase = newPhrase()) else null
        at.value = to
        look()
    }

    fun back() {
        screen.value.back?.let(::navigate)
    }

    override fun openAgain() {
        Core.scope.launch { Core.open() }
    }

    // ------------------------------------------------------------ first start

    override fun edit(start: Start) {
        this.start.value = start
    }

    /** "Continue", on any of the ways to begin. */
    override fun begin() {
        val s = start.value
        val sz = Core.now() ?: return
        val (name, device) = s.name.trim() to s.device.trim()
        if ((s.way != Way.OtherDevice && name.isEmpty()) || device.isEmpty()) {
            message.value = "Please fill in the names."
            return
        }
        val found = parseLink(s.link)
        when (s.way) {
            Way.New -> if (s.phrase == null) start.value = s.copy(phrase = newPhrase(), written = false) else if (s.written) introduce(sz, name, device, s.phrase) {}
            Way.OtherDevice -> when (found?.purpose) {
                null -> message.value = "This isn't a complete ShareZone link."
                Purpose.DEVICE -> task { it.join(found.link, device, null) }
                else -> message.value = "This link isn't for one of your own devices. On your other device, choose “Invite”, then “A device of mine”."
            }
            Way.LostDevices ->
                if (found?.purpose != Purpose.RECOVER) message.value = "Ask someone in your zone for a link: “Invite”, then “Someone who lost their devices”."
                else introduce(sz, name, device, s.words) { it.join(found.link, null, null) }
        }
    }

    private fun introduce(sz: ShareZone, name: String, device: String, words: String, then: suspend (ShareZone) -> Unit) = task {
        it.introduce(name, device, words)
        val tapped = start.value.takeIf { s -> s.way == Way.New }?.link.orEmpty()
        start.value = Start()
        at.value = Screen.Home
        if (parseLink(tapped) != null) {
            link.value = LinkForm(tapped)
            at.value = Screen.Link
        }
        Core.lists(sz)
        Work.armAll(ctx)
        then(it)
    }

    override fun copyPhrase(words: String) {
        copy(words, secret = true)
        message.value = "Copied. Paste them into your password manager, for example."
    }

    override fun setWritten(written: Boolean) = renewal.update { it?.copy(written = written) }

    override fun renewPhrase() {
        val words = renewal.value?.takeIf { it.written }?.phrase ?: return
        task {
            val failed = it.renewPhrase(words)
            message.value = if (failed.isEmpty()) "Your new recovery phrase works in all your zones. Your other devices ask whether it was you: say yes there."
            else "The new recovery phrase doesn't work in ${failed.joinToString()} yet. Try again."
            navigate(Screen.Settings)
        }
    }

    override fun answerPhrase(id: String, yes: Boolean) = task {
        it.answerPhrase(id, yes)
        Core.lists(it)
        message.value = if (yes) "The new recovery phrase is used from now on." else "It doesn't work, and the device that made it is no longer in these zones."
    }

    private fun copy(text: String, secret: Boolean = false) {
        val clip = ClipData.newPlainText("ShareZone", text)
        // Then the system doesn't show it when it says that something was copied.
        if (secret) clip.description.extras = PersistableBundle().apply {
            putBoolean(if (Build.VERSION.SDK_INT >= 33) ClipDescription.EXTRA_IS_SENSITIVE else "android.content.extra.IS_SENSITIVE", true)
        }
        ctx.getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
    }

    // ------------------------------------------------------------ links

    /** A link was tapped or scanned with another app: show it, and wait for the user to go on. */
    fun arrived(text: String) {
        val found = parseLink(text)
        if (found == null) {
            message.value = "This isn't a complete ShareZone link."
            return
        }
        // Whichever of the two is on screen, once it's known.
        link.value = LinkForm(found.link)
        val way = when (found.purpose) {
            Purpose.PERSON -> Way.New
            Purpose.DEVICE -> Way.OtherDevice
            Purpose.RECOVER -> Way.LostDevices
        }
        if (start.value.phrase == null) start.value = start.value.copy(way = way, link = found.link) else start.value = start.value.copy(link = found.link)
        navigate(Screen.Link)
    }

    override fun edit(link: LinkForm) {
        this.link.value = link
    }

    override fun openLink() {
        val l = link.value
        val sz = Core.now() ?: return
        val found = parseLink(l.link)
        when {
            found == null -> message.value = "This isn't a complete ShareZone link."
            found.purpose == Purpose.RECOVER && l.words.isBlank() && !sz.knowsPhrase() -> {
                link.value = l.copy(needsWords = true)
                message.value = "This link brings back someone who lost their devices. It needs your recovery phrase, too."
            }
            else -> task {
                it.join(found.link, null, l.words.trim().ifEmpty { null })
                link.value = LinkForm()
                navigate(Screen.Home)
            }
        }
    }

    override fun invite(zone: String, purpose: Purpose, role: Role) = task {
        it.invite(zone, purpose, role)
        navigate(Screen.Zone(zone))
    }

    override fun copyLink(p: PairingRecord, zoneName: String) {
        copy(shareText(p, zoneName))
        message.value = "Copied."
    }

    override fun shareLink(p: PairingRecord, zoneName: String) {
        val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, shareText(p, zoneName))
        ctx.startActivity(Intent.createChooser(send, "Send link").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }

    override fun confirm(pairing: ULong) {
        Core.now()?.confirmPairing(pairing)
    }

    override fun cancel(pairing: ULong) {
        Core.now()?.cancelPairing(pairing)
    }

    /** Take what's done off the list, and say so. */
    private fun settle(all: List<PairingRecord>) {
        val sz = Core.now() ?: return
        for (p in all) {
            val zone = (p.stage as? Stage.Done)?.zoneId ?: continue
            sz.cancelPairing(p.id)
            Core.lists(sz)
            val name = Core.zones.value.firstOrNull { it.id == zone }?.name.orEmpty()
            // One's own zones are there: new ones probably belong on the same server.
            if (p.zoneId == null && p.purpose != Purpose.PERSON && saved.getString(SERVER, null) == null) parseLink(p.link)?.let { save(it.server) }
            message.value = when {
                p.zoneId != null && p.purpose == Purpose.DEVICE -> "Your other device has all your zones now."
                p.zoneId != null -> "${p.who ?: "The other side"} is in “$name” now."
                p.purpose == Purpose.DEVICE -> "This phone has all your zones now."
                else -> "You're in “$name” now."
            }
            if (p.zoneId == null) {
                start.value = Start()
                Work.armAll(ctx)
                navigate(if (p.purpose == Purpose.DEVICE) Screen.Home else Screen.Zone(zone))
            }
        }
    }

    private fun save(used: String) {
        saved.edit().putString(SERVER, used).apply()
        server.value = used
    }

    // ------------------------------------------------------------ zones

    /** Look for new photos and share them. The others' news come by themselves. */
    fun refresh() {
        if (Core.me.value == null) return
        look()
        Core.scope.launch {
            val sz = Core.get() ?: return@launch
            runCatching { MediaScanner.share(ctx, sz, gone = true) }.onFailure { message.value = it.explain() }
        }
    }

    fun syncNow() = task {
        MediaScanner.share(ctx, it, gone = true)
        it.sync()
    }

    override fun createZone(server: String, name: String) {
        val at = server.trim()
        if (name.isBlank() || at.isEmpty()) {
            message.value = if (name.isBlank()) "Give the zone a name." else "Enter the address of a server. You or someone you know runs it."
            return
        }
        task {
            val id = it.createZone(at, name)
            save(at)
            Core.lists(it)
            navigate(Screen.Zone(id))
        }
    }

    override fun rename(zone: String, name: String) = task { it.renameZone(zone, name) }

    override fun setDays(zone: String, days: Int) = task {
        it.setDays(zone, days.toUInt())
        message.value = "This counts for files shared from now on."
    }

    override fun setZoneStripGps(zone: String, on: Boolean) = task { it.setZoneStripGps(zone, on) }

    override fun setPublish(zone: String, on: Boolean) = task {
        it.setZonePublish(zone, on)
        Core.lists(it)
    }

    override fun setAutoPull(zone: String, on: Boolean) = task {
        it.setAutoPull(zone, on)
        Core.lists(it)
    }

    override fun setRole(zone: String, member: String, role: Role) = task { it.setRole(zone, member, role) }

    override fun removePerson(zone: String, member: String, name: String) = task {
        it.removePerson(zone, member)
        message.value = "$name is no longer in this zone."
    }

    override fun removeDevice(zone: String, device: String) = task {
        it.removeDevice(zone, device)
        message.value = "Removed from this zone. If you lost it, do the same in your other zones."
    }

    override fun leave(zone: String) = task {
        it.leave(zone)
        navigate(Screen.Home)
    }

    override fun forget(zone: String) = task {
        it.forget(zone)
        navigate(Screen.Home)
    }

    // ------------------------------------------------------------ files

    private fun download(f: FileRecord) {
        val sz = Core.now() ?: return
        // Not in this screen's scope: it goes on without it.
        Core.scope.launch {
            try {
                sz.download(f.zoneId, f.id)
            } catch (e: SzException) {
                // Once it had begun, the list of transfers says what became of it.
                if (e.explain() != "stopped" && sz.transfers().none { it.fileId == f.id }) message.value = "Couldn't get ${f.name}: ${e.explain()}"
            }
        }
    }

    override fun decide(transfer: ULong, yes: Boolean) {
        if (Core.now()?.decide(transfer, yes) == false && yes) message.value = "They have given up meanwhile."
    }

    private fun open(f: FileRecord) = with(f.sharedUri()) {
        if (this != null && runCatching { Files.open(ctx, this, f.mime) }.isFailure) message.value = "Can't open it (was it deleted?)"
    }

    /** Hand the file to another app through the share sheet. */
    private fun send(f: FileRecord) = with(f.sharedUri()) {
        if (this != null && runCatching { Files.send(ctx, this, f.mime) }.isFailure) message.value = "Can't send it (was it deleted?)"
    }

    private fun unshare(f: FileRecord) = task {
        it.unshare(f.id)
        message.value = "No longer shared. The file itself stays where it is."
    }

    // ------------------------------------------------------------ in front or not

    fun onVisible() {
        Notes.visible = true
        Notes.show(ctx)
        Awake.hold("screen")
        look()
        refresh()
        Presence.start(ctx)
    }

    fun onHidden() {
        Notes.visible = false
        Notes.show(ctx)
        Awake.release("screen")
    }

    // ------------------------------------------------------------ settings

    override fun setPrefs(p: PrefsRecord) {
        prefs.value = p
        task { it.setPrefs(p) }
    }

    override fun askStartOver(ask: Boolean) {
        over.value = if (ask) Over.Sure else null
    }

    override fun startOver(anyway: Boolean) {
        over.value = Over.Working
        viewModelScope.launch {
            try {
                Core.scope.async { Core.startOver(anyway) }.await()
                over.value = null
                server.value = ""
                link.value = LinkForm()
                at.value = Screen.Home
            } catch (e: SzException) {
                over.value = Over.Unreachable
            }
        }
    }

    override fun setPresence(on: Boolean) {
        Presence.set(ctx, on)
        look()
    }

    override fun setUpPush() {
        Push.again(ctx)
        look()
    }

    companion object {
        private const val SERVER = "zone_server"
    }
}
