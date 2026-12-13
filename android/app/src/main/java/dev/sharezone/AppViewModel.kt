package dev.sharezone

import android.app.Application
import android.os.Build
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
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
import uniffi.sharezone_ffi.ShareZone
import uniffi.sharezone_ffi.SzException
import uniffi.sharezone_ffi.ZoneRecord

sealed interface Screen {
    data object Setup : Screen
    data object Pending : Screen
    data object Home : Screen
    data class Zone(val id: String) : Screen
    data object Devices : Screen
}

class AppViewModel(app: Application) : AndroidViewModel(app) {
    private val ctx get() = getApplication<Application>()

    private val _screen = MutableStateFlow<Screen>(Screen.Setup)
    val screen: StateFlow<Screen> = _screen.asStateFlow()
    val busy = MutableStateFlow(false)
    val message = MutableStateFlow<String?>(null)
    val zones = MutableStateFlow<List<ZoneRecord>>(emptyList())
    val entries = MutableStateFlow<List<EntryRecord>>(emptyList())
    val publish = MutableStateFlow(true)
    val devices = MutableStateFlow<List<DeviceRecord>>(emptyList())
    val access = MutableStateFlow(MediaScanner.access(app))
    private var pendingPoll: Job? = null

    private fun describe(e: Throwable): String = when (e) {
        is SzException.Server -> e.msg
        is SzException.Network -> "Can't reach the server (${e.msg})"
        is SzException.Security -> "Security check failed: ${e.msg}"
        is SzException.Other -> e.msg
        else -> e.message ?: e.javaClass.simpleName
    }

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
        task {
            when (it.deviceState()) {
                "active" -> {
                    if (_screen.value == Screen.Setup || _screen.value == Screen.Pending) _screen.value = Screen.Home
                    refresh()
                }
                "pending" -> showPending()
                else -> {
                    message.value = "This device was revoked. Sign in again."
                    signOut()
                }
            }
        }
    }

    fun navigate(s: Screen) {
        _screen.value = s
        when (s) {
            is Screen.Zone -> openZone(s.id)
            Screen.Devices -> loadDevices()
            Screen.Home -> refresh()
            else -> {}
        }
    }

    fun back() {
        when (_screen.value) {
            is Screen.Zone, Screen.Devices -> navigate(Screen.Home)
            else -> {}
        }
    }

    // ------------------------------------------------------------ setup

    private fun afterLogin(state: String) {
        Work.armAll(ctx)
        if (state == "pending") showPending() else {
            _screen.value = Screen.Home
            refresh()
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
                }
            }
        }
    }

    fun signOut() {
        viewModelScope.launch(Dispatchers.IO) {
            runCatching { Core.get()?.logout() }
            Core.reset()
            zones.value = emptyList()
            _screen.value = Screen.Setup
        }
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
        zones.value = sz.zones()
        (screen.value as? Screen.Zone)?.let { entries.value = sz.entries(it.id) }
    }

    private fun openZone(id: String) {
        val sz = Core.get() ?: return
        entries.value = runCatching { sz.entries(id) }.getOrDefault(emptyList())
        publish.value = runCatching { sz.zonePublish(id) }.getOrDefault(true)
        task {
            it.syncZone(id)
            entries.value = it.entries(id)
            zones.value = it.zones()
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

    // ------------------------------------------------------------ devices

    fun loadDevices() = task { devices.value = it.ownDevices() }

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
