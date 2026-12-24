package dev.sharezone

import android.app.Application
import android.os.Build
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.sharezone_ffi.DeviceRecord
import uniffi.sharezone_ffi.EntryRecord
import uniffi.sharezone_ffi.EventListener
import uniffi.sharezone_ffi.NewIdentityRecord
import uniffi.sharezone_ffi.ShareZone
import uniffi.sharezone_ffi.SzException
import uniffi.sharezone_ffi.TransferPrefsRecord
import uniffi.sharezone_ffi.TransferRecord
import uniffi.sharezone_ffi.ZoneRecord

sealed interface Screen {
    data object Setup : Screen
    /** Signed in, but the server hasn't said yet whether this phone is approved. */
    data object Connecting : Screen
    data object Pending : Screen
    data object Home : Screen
    data class Zone(val id: String) : Screen
    data object Devices : Screen
    data object Settings : Screen
    data object Health : Screen

    /** Somewhere to go back to inside the app. */
    val hasBack get() = this is Zone || this == Devices || this == Settings || this == Health
}

/** What signing out means right now. */
enum class SignOut { Checking, Normal, OnlyDevice, Offline }

class AppViewModel(app: Application) : AndroidViewModel(app) {
    private val ctx get() = getApplication<Application>()

    private val _screen = MutableStateFlow<Screen>(if (signedIn()) Screen.Connecting else Screen.Setup)
    val screen: StateFlow<Screen> = _screen.asStateFlow()
    val busy = MutableStateFlow(false)
    val message = MutableStateFlow<String?>(null)
    val zones = MutableStateFlow<List<ZoneRecord>>(emptyList())
    val entries = MutableStateFlow<List<EntryRecord>>(emptyList())
    /** Names of the open zone's devices by id. */
    val deviceNames = MutableStateFlow<Map<String, String>>(emptyMap())
    /** The entry open in the gallery. */
    val viewing = MutableStateFlow<String?>(null)
    val fileActions = FileActions(download = ::download, stop = { cancelTransfer(it.requestId) }, open = ::open, share = ::send)
    val publish = MutableStateFlow(true)
    val devices = MutableStateFlow<List<DeviceRecord>>(emptyList())
    /** The same on all of the user's devices; others compare it after the user started over. */
    val accountFingerprint = MutableStateFlow<String?>(null)
    /** Zone members who started over with new devices and aren't confirmed yet. */
    val identities = MutableStateFlow<List<NewIdentityRecord>>(emptyList())
    /** Anchors the user put off ("Not now") until the app restarts. */
    private val identitiesLater = mutableSetOf<String>()
    val signOutQuestion = MutableStateFlow<SignOut?>(null)
    val access = MutableStateFlow(MediaScanner.access(app))
    val transfers = MutableStateFlow<List<TransferRecord>>(emptyList())
    val prefs = MutableStateFlow<TransferPrefsRecord?>(null)
    val pushStatus = MutableStateFlow("")
    val health = MutableStateFlow<Health.State?>(null)
    val autoPull = MutableStateFlow(false)
    val userId: String? get() = Core.get()?.let { runCatching { it.userId() }.getOrNull() }
    /** On [Screen.Connecting]: the last attempt failed, the next one follows by itself. */
    val unreachable = MutableStateFlow(false)
    private var connecting: Job? = null
    private var pendingPoll: Job? = null
    private var transferWatch: Job? = null
    private var syncSoon: Job? = null

    private fun describe(e: Throwable): String = when (e) {
        is SzException.Server -> e.msg
        is SzException.Network -> "Can't reach the server (${e.msg})"
        is SzException.Security -> "Security check failed: ${e.msg}"
        is SzException.Other -> e.msg
        else -> e.message ?: e.javaClass.simpleName
    }

    private fun signedIn() = Core.get()?.isSignedIn() == true

    /** No answer from ShareZone itself: no connection, or only a proxy in front of it answers. */
    private fun isUnreachable(e: Throwable) =
        e is SzException.Network || (e is SzException.Server && e.status >= 500u)

    /** Run [block] off the main thread with a busy indicator; errors become a message. */
    private fun task(block: suspend (ShareZone) -> Unit) {
        val sz = Core.get() ?: return
        viewModelScope.launch {
            busy.value = true
            try {
                withContext(Dispatchers.IO) { block(sz) }
            } catch (e: Exception) {
                message.value = describe(e)
            } finally {
                busy.value = false
            }
        }
    }

    fun start() {
        val sz = Core.get()
        if (sz == null || !sz.isSignedIn()) {
            _screen.value = Screen.Setup
            return
        }
        if (_screen.value == Screen.Setup) _screen.value = Screen.Connecting
        connecting?.cancel()
        connecting = viewModelScope.launch {
            while (isActive) {
                busy.value = true
                val state = try {
                    withContext(Dispatchers.IO) { sz.deviceState() }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    if (_screen.value != Screen.Connecting) {
                        message.value = describe(e)
                        return@launch
                    }
                    if (!isUnreachable(e)) {
                        message.value = describe(e)
                        _screen.value = Screen.Setup
                        return@launch
                    }
                    null
                } finally {
                    busy.value = false
                }
                if (state != null) {
                    unreachable.value = false
                    arrived(state)
                    return@launch
                }
                unreachable.value = true
                delay(5000)
            }
        }
    }

    private fun arrived(state: String) {
        when (state) {
            "active" -> {
                if (_screen.value == Screen.Connecting || _screen.value == Screen.Pending) _screen.value = Screen.Home
                refresh()
                Transfers.registerPush(ctx)
                onVisible()
            }
            "pending" -> showPending()
            else -> {
                message.value = "This device was revoked. Sign in again."
                signOut(anyway = true)
            }
        }
    }

    fun navigate(s: Screen) {
        viewing.value = null
        _screen.value = s
        when (s) {
            is Screen.Zone -> openZone(s.id)
            Screen.Devices -> loadDevices()
            Screen.Settings -> loadSettings()
            Screen.Health -> health.value = Health.check(ctx)
            Screen.Home -> refresh()
            else -> {}
        }
    }

    fun back() {
        when (_screen.value) {
            is Screen.Zone, Screen.Devices, Screen.Settings -> navigate(Screen.Home)
            Screen.Health -> navigate(Screen.Settings)
            else -> {}
        }
    }

    // ------------------------------------------------------------ setup

    private fun afterLogin(state: String) {
        Work.armAll(ctx)
        Transfers.registerPush(ctx)
        if (state == "pending") showPending() else {
            _screen.value = Screen.Home
            refresh()
            onVisible()
        }
    }

    fun signIn(server: String, user: String, password: String) {
        viewModelScope.launch {
            busy.value = true
            try {
                val state = withContext(Dispatchers.IO) {
                    Core.open(server).login(user, password, Build.MODEL)
                }
                afterLogin(state)
            } catch (e: Exception) {
                message.value = describe(e)
            } finally {
                busy.value = false
            }
        }
    }

    /** `invite` may be a bare token or text containing `sharezone:invite:<token>`. */
    fun redeem(server: String, invite: String, user: String, password: String) {
        val token = Regex("sharezone:invite:([A-Za-z0-9_-]+)").find(invite)?.groupValues?.get(1) ?: invite.trim()
        viewModelScope.launch {
            busy.value = true
            try {
                val state = withContext(Dispatchers.IO) {
                    val sz = Core.open(server)
                    sz.redeemInvite(token, user, password)
                    sz.login(user, password, Build.MODEL)
                }
                afterLogin(state)
            } catch (e: Exception) {
                message.value = describe(e)
            } finally {
                busy.value = false
            }
        }
    }

    private fun showPending() {
        _screen.value = Screen.Pending
        pendingPoll?.cancel()
        pendingPoll = viewModelScope.launch(Dispatchers.IO) {
            while (isActive && _screen.value == Screen.Pending) {
                delay(3000)
                val st = runCatching { Core.get()?.deviceState() }.getOrNull()
                if (st == "active") {
                    _screen.value = Screen.Home
                    refresh()
                    onVisible()
                }
            }
        }
    }

    /** Ask before signing out; what it means depends on whether there is another device. */
    fun askSignOut() {
        val sz = Core.get() ?: return
        signOutQuestion.value = SignOut.Checking
        viewModelScope.launch(Dispatchers.IO) {
            val meaning = runCatching { sz.isOnlyDevice() }.fold(
                { only -> if (only) SignOut.OnlyDevice else SignOut.Normal },
                { e -> if (isUnreachable(e)) SignOut.Offline else SignOut.Normal },
            )
            // Unless it was cancelled meanwhile.
            signOutQuestion.compareAndSet(SignOut.Checking, meaning)
        }
    }

    /**
     * Removes this phone from the user's devices (zones change their keys) and forgets everything.
     * If the server can't be told, only with [anyway]: it would go on counting this phone, and
     * without another device the user couldn't sign in again.
     */
    fun signOut(anyway: Boolean) {
        signOutQuestion.value = null
        viewModelScope.launch(Dispatchers.IO) {
            busy.value = true
            val told = runCatching { Core.get()?.signOut() }.isSuccess
            busy.value = false
            if (!told && !anyway) {
                signOutQuestion.value = SignOut.Offline
                return@launch
            }
            withContext(Dispatchers.Main) { onHidden() }
            Transfers.unregisterPush(ctx)
            Presence.set(ctx, false)
            Core.reset()
            zones.value = emptyList()
            identities.value = emptyList()
            viewing.value = null
            _screen.value = Screen.Setup
        }
    }

    /** The person confirmed the fingerprint: trust their new devices, then catch up. */
    fun confirmIdentity(n: NewIdentityRecord) = task {
        try {
            it.confirmIdentity(n.userId, n.anchor)
        } finally {
            loadIdentities(it) // refused if they started over once more: show the current one
        }
        refresh()
    }

    fun laterIdentity(n: NewIdentityRecord) {
        identitiesLater += n.anchor
        identities.value = identities.value - n
    }

    private fun loadIdentities(sz: ShareZone) {
        identities.value = sz.newIdentities().filter { it.anchor !in identitiesLater }
    }

    // ------------------------------------------------------------ zones

    /** Scan, hash and sync everything, then reload what's on screen. */
    fun refresh() = task { sz ->
        access.value = MediaScanner.access(ctx)
        MediaScanner.scan(ctx, sz)
        MediaScanner.reconcile(ctx, sz)
        MediaScanner.hashPending(ctx, sz)
        val results = sz.syncAll()
        results.firstOrNull { it.error != null }?.let { message.value = "Sync: ${it.error}" }
        loadIdentities(sz)
        zones.value = sz.zones()
        (screen.value as? Screen.Zone)?.let { entries.value = sz.entries(it.id) }
    }

    private fun openZone(id: String) {
        val sz = Core.get() ?: return
        entries.value = runCatching { sz.entries(id) }.getOrDefault(emptyList())
        publish.value = runCatching { sz.zonePublish(id) }.getOrDefault(true)
        autoPull.value = runCatching { sz.autoPull(id) }.getOrDefault(false)
        deviceNames.value = emptyMap()
        // Quietly: without an answer the files are from "another device".
        viewModelScope.launch(Dispatchers.IO) {
            runCatching { sz.deviceNames(id) }.onSuccess { if (screen.value == Screen.Zone(id)) deviceNames.value = it }
        }
        task {
            it.syncZone(id)
            entries.value = it.entries(id)
            zones.value = it.zones()
            loadIdentities(it)
        }
    }

    fun createZone(name: String) = task {
        val id = it.createZone(name)
        zones.value = it.zones()
        _screen.value = Screen.Zone(id)
        entries.value = it.entries(id)
    }

    fun setPublish(zone: String, on: Boolean) {
        Core.get()?.setZonePublish(zone, on)
        publish.value = on
    }

    fun admit(zone: String, userId: String, role: String) = task {
        it.addMember(zone, userId, role)
        zones.value = it.zones()
    }

    fun setAutoPull(zone: String, on: Boolean) {
        Core.get()?.setAutoPull(zone, on)
        autoPull.value = on
        if (on) viewModelScope.launch(Dispatchers.IO) { Transfers.autoPull(ctx) }
    }

    fun setRole(zone: String, user: String, role: String) = task {
        it.setMemberRole(zone, user, role)
        zones.value = it.zones()
    }

    fun removeMember(zone: String, user: String) = task {
        it.removeMember(zone, user)
        zones.value = it.zones()
    }

    fun renameZone(zone: String, name: String) = task {
        it.renameZone(zone, name)
        zones.value = it.zones()
    }

    fun setZoneStripGps(zone: String, on: Boolean) = task {
        it.setZoneStripGps(zone, on)
        zones.value = it.zones()
    }

    fun setExpiry(zone: String, days: Int) = task {
        it.setZoneExpiry(zone, days.toUInt())
        zones.value = it.zones()
    }

    /** Creates an invite and hands the text to [onReady] (on the main thread) for sharing. */
    fun invite(zone: String, role: String, onReady: (String) -> Unit) {
        val sz = Core.get() ?: return
        viewModelScope.launch {
            try {
                val inv = withContext(Dispatchers.IO) { sz.createZoneInvite(zone, role) }
                onReady("Join my ShareZone: install the app, choose \"I have an invite\" and paste this:\nsharezone:invite:${inv.token}")
            } catch (e: Exception) {
                message.value = describe(e)
            }
        }
    }

    // ------------------------------------------------------------ live updates and transfers (M4)

    init {
        // In stay-connected mode the service owns the event stream.
        viewModelScope.launch { Presence.events.collect { if (transferWatch != null) show(it) } }
    }

    /** Bring what's on screen up to date after an event. */
    private fun show(kind: String) {
        when (kind) {
            "entry_added", "entry_deleted", "keys_updated", "roster_changed", "zone_updated" -> syncLater()
            "device_changed" -> {
                // A member's device too: they may have started over.
                syncLater()
                if (_screen.value == Screen.Devices) loadDevices()
            }
            Presence.STOPPED -> Core.get()?.let { sz -> if (!Presence.enabled(ctx)) viewModelScope.launch(Dispatchers.IO) { sz.startEvents(listener) } }
        }
    }

    private val listener = object : EventListener {
        override fun onConnected(resync: Boolean) {
            // Also without a gap in the events: with lists kept on the devices, the others are asked.
            if (resync) refresh() else syncLater()
        }

        override fun onEvent(kind: String, zoneId: String?, serve: String?) {
            serve?.let { Transfers.serve(ctx, it) }
            show(kind)
        }

        override fun onDisconnected(reason: String) {}
    }

    /** The app is in front: live events, open requests, transfer progress. */
    fun onVisible() {
        val sz = Core.get() ?: return
        if (!sz.isSignedIn() || _screen.value in listOf(Screen.Setup, Screen.Connecting, Screen.Pending)) return
        health.value = Health.check(ctx)
        viewModelScope.launch(Dispatchers.IO) {
            // In stay-connected mode the service owns the event stream.
            if (Presence.enabled(ctx)) Presence.start(ctx) else sz.startEvents(listener)
            // Requests that arrived while no push could reach this phone.
            runCatching { sz.incomingRequests() }.getOrDefault(emptyList()).forEach { Transfers.serve(ctx, it) }
        }
        transferWatch?.cancel()
        transferWatch = viewModelScope.launch(Dispatchers.IO) {
            val failedSeen = mutableSetOf<String>()
            var doneSeen = 0
            while (isActive) {
                val list = sz.transfers()
                transfers.value = list
                list.filter { it.phase == "failed" && it.direction == "receive" && failedSeen.add(it.requestId) }
                    .forEach { message.value = "Couldn't get ${it.name}: ${it.detail}" }
                val done = list.count { it.phase == "done" }
                if (done != doneSeen) {
                    doneSeen = done
                    (screen.value as? Screen.Zone)?.let { z -> entries.value = runCatching { sz.entries(z.id) }.getOrDefault(entries.value) }
                }
                if (sz.waitTransfersChanged(5000uL)) delay(200) // at most ~5 redraws a second
            }
        }
    }

    fun onHidden() {
        connecting?.cancel() // MainActivity starts it again
        if (!Presence.enabled(ctx)) Core.get()?.stopEvents()
        transferWatch?.cancel()
        transferWatch = null
    }

    private fun syncLater() {
        syncSoon?.cancel()
        syncSoon = viewModelScope.launch {
            delay(1500)
            val sz = Core.get() ?: return@launch
            withContext(Dispatchers.IO) {
                runCatching {
                    val z = (screen.value as? Screen.Zone)?.id
                    if (z != null) {
                        sz.syncZone(z)
                        entries.value = sz.entries(z)
                    } else {
                        sz.syncAll()
                    }
                    zones.value = sz.zones()
                    // Someone in a zone may have started over.
                    loadIdentities(sz)
                }
                Transfers.autoPull(ctx)
            }
        }
    }

    fun download(e: EntryRecord) = Transfers.download(ctx, e.zoneId, e.id, e.mime)

    fun cancelTransfer(id: String) = Transfers.cancel(ctx, id)

    fun decide(id: String, accept: Boolean) = Transfers.decide(ctx, id, accept)

    fun open(e: EntryRecord) {
        val uri = e.sharedUri() ?: return
        try {
            Transfers.open(ctx, uri, e.mime)
        } catch (ex: Exception) {
            message.value = "Can't open it (was it deleted?)"
        }
    }

    /** Hand the file to another app through the share sheet. */
    private fun send(e: EntryRecord) {
        val uri = e.sharedUri() ?: return
        try {
            Transfers.send(ctx, uri, e.mime)
        } catch (ex: Exception) {
            message.value = "Can't send it (was it deleted?)"
        }
    }

    fun setPrefs(p: TransferPrefsRecord) {
        Core.get()?.let { runCatching { it.setTransferPrefs(p) } }
        prefs.value = p
    }

    fun setPresence(on: Boolean) {
        Presence.set(ctx, on)
        if (!on) Core.get()?.let { sz -> viewModelScope.launch(Dispatchers.IO) { sz.startEvents(listener) } }
        health.value = Health.check(ctx)
    }

    fun setUpPush() {
        Transfers.registerPush(ctx)
        pushStatus.value = Transfers.pushStatus(ctx)
    }

    // ------------------------------------------------------------ devices

    fun loadDevices() = task {
        accountFingerprint.value = it.accountFingerprint()
        devices.value = it.ownDevices()
    }

    private fun loadSettings() {
        prefs.value = Core.get()?.let { runCatching { it.transferPrefs() }.getOrNull() }
        pushStatus.value = Transfers.pushStatus(ctx)
    }

    fun approve(deviceOrQr: String, name: String) = task {
        it.approveDevice(deviceOrQr, name)
        devices.value = it.ownDevices()
        message.value = "Device approved"
    }

    fun revoke(id: String) = task {
        it.revokeDevice(id)
        devices.value = it.ownDevices()
    }
}
