package dev.sharezone

import uniffi.sharezone_ffi.PhraseQuestion
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import uniffi.sharezone_ffi.MeRecord
import uniffi.sharezone_ffi.PairingRecord
import uniffi.sharezone_ffi.Policy
import uniffi.sharezone_ffi.PrefsRecord
import uniffi.sharezone_ffi.TransferRecord
import uniffi.sharezone_ffi.ZoneRecord

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AppUi(vm: AppViewModel, onRequestAccess: () -> Unit) {
    val screen by vm.screen.collectAsStateWithLifecycle()
    val busy by vm.busy.collectAsStateWithLifecycle()
    val msg by vm.message.collectAsStateWithLifecycle()
    val snack = remember { SnackbarHostState() }
    LaunchedEffect(msg) {
        msg?.let {
            snack.showSnackbar(it)
            vm.message.compareAndSet(it, null)
        }
    }
    val zones by Core.zones.collectAsStateWithLifecycle()
    val pairings by Core.pairings.collectAsStateWithLifecycle()
    val transfers by Core.transfers.collectAsStateWithLifecycle()
    val phrases by Core.phrases.collectAsStateWithLifecycle()
    val zone = zones.firstOrNull { it.id == screen.ofZone }
    val title = when (screen) {
        is Screen.Zone -> zone?.name ?: "Zone"
        is Screen.Invite -> "Invite to ${zone?.name ?: "zone"}"
        is Screen.People -> "People in ${zone?.name ?: "zone"}"
        is Screen.ZoneSettings -> "Settings of ${zone?.name ?: "zone"}"
        Screen.Link -> "Open a link"
        Screen.Settings -> "Settings"
        Screen.Health -> "Check setup"
        Screen.NewPhrase -> "New recovery phrase"
        else -> "ShareZone"
    }
    Scaffold(
        topBar = {
            Column {
                TopAppBar(
                    title = { Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                    navigationIcon = { if (screen.back != null) TextButton(onClick = vm::back) { Text("Back") } },
                    actions = {
                        if (screen == Screen.Home) {
                            TextButton(onClick = { vm.navigate(Screen.Settings) }) { Text("Settings") }
                            TextButton(onClick = vm::syncNow, enabled = !busy) { Text("Sync") }
                        }
                    },
                )
                if (busy) LinearProgressIndicator(Modifier.fillMaxWidth().height(4.dp)) else Box(Modifier.height(4.dp))
            }
        },
        snackbarHost = { SnackbarHost(snack) },
        contentWindowInsets = WindowInsets(0),
    ) { pad ->
        Box(Modifier.padding(pad).fillMaxSize().imePadding()) {
            /** Questions and codes come first, wherever the user is. */
            @Composable
            fun page(content: LazyListScope.() -> Unit) = Page(pairings, transfers, zones, vm, phrases, content)
            when (val s = screen) {
                Screen.Opening -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
                is Screen.Broken -> BrokenScreen(s.why, vm)
                Screen.Welcome -> WelcomeScreen(vm.start.collectAsStateWithLifecycle().value, busy, pairings, zones, vm)
                Screen.Home -> {
                    val access by vm.access.collectAsStateWithLifecycle()
                    val health by vm.health.collectAsStateWithLifecycle()
                    val broken by Core.broken.collectAsStateWithLifecycle()
                    val server by vm.server.collectAsStateWithLifecycle()
                    page { home(zones, broken, access, health?.problems ?: 0, server, busy, vm, onRequestAccess) }
                }
                Screen.Link -> {
                    val link by vm.link.collectAsStateWithLifecycle()
                    page { item { Spaced { LinkPage(link, busy, vm) } } }
                }
                Screen.Settings -> {
                    val prefs by vm.prefs.collectAsStateWithLifecycle()
                    val push by vm.pushStatus.collectAsStateWithLifecycle()
                    val me by Core.me.collectAsStateWithLifecycle()
                    val theme by Look.theme.collectAsStateWithLifecycle()
                    val over by vm.over.collectAsStateWithLifecycle()
                    page { item { Spaced { SettingsPage(prefs, push, me, zones, theme, over, vm) } } }
                }
                Screen.NewPhrase -> {
                    val new by vm.renewal.collectAsStateWithLifecycle()
                    page { new?.phrase?.let { words -> item { Spaced { PhrasePage(words, new?.written == true, busy, true, vm::setWritten, vm::renewPhrase, vm::back, vm) } } } }
                }
                Screen.Health -> {
                    val health by vm.health.collectAsStateWithLifecycle()
                    page { health?.let { item { Spaced { HealthPage(it, onRequestAccess, vm) } } } }
                }
                is Screen.Zone -> {
                    val files by vm.files.collectAsStateWithLifecycle()
                    page { zone?.let { zoneItems(it, files.filter { f -> f.zoneId == s.id }, transfers, vm.fileActions, vm) { id -> vm.viewing.value = id } } }
                }
                is Screen.Invite -> page { zone?.let { item { Spaced { InvitePage(it, busy, vm) } } } }
                is Screen.People -> page { zone?.let { item { Spaced { PeoplePage(it, vm) } } } }
                is Screen.ZoneSettings -> page { zone?.let { item { Spaced { ZoneSettingsPage(it, vm) } } } }
            }
        }
    }
    val viewing by vm.viewing.collectAsStateWithLifecycle()
    viewing?.let { id ->
        val files by vm.files.collectAsStateWithLifecycle()
        Gallery(files, transfers, id, vm.fileActions, onTurn = { vm.viewing.value = it }, onClose = { vm.viewing.value = null }, messages = { SnackbarHost(snack) })
    }
}

@Composable
fun Page(pairings: List<PairingRecord>, transfers: List<TransferRecord>, zones: List<ZoneRecord>, does: Actions, phrases: List<PhraseQuestion> = emptyList(), content: LazyListScope.() -> Unit) {
    val below = WindowInsets.navigationBars.asPaddingValues().calculateBottomPadding()
    LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(start = 16.dp, end = 16.dp, top = 4.dp, bottom = below + 24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        if (pairings.isNotEmpty() || phrases.isNotEmpty() || transfers.any { it.phase == uniffi.sharezone_ffi.Phase.Question }) item(key = "cards") {
            Spaced {
                AskCards(transfers, does)
                phrases.forEach { PhraseCard(it, does) }
                PairingCards(pairings, zones, does)
            }
        }
        content()
    }
}

@Composable
fun Spaced(content: @Composable () -> Unit) = Column(verticalArrangement = Arrangement.spacedBy(12.dp)) { content() }

@Composable
fun BrokenScreen(why: String, does: Actions) = Column(Modifier.padding(24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
    Text("ShareZone can't open its data", style = MaterialTheme.typography.headlineSmall)
    Text(why, color = MaterialTheme.colorScheme.error)
    Text("Nothing is lost.")
    Button(does::openAgain) { Text("Try again") }
}

// ---------------------------------------------------------------- home

fun LazyListScope.home(zones: List<ZoneRecord>, broken: List<String>, access: MediaScanner.Access, problems: Int, server: String, busy: Boolean, does: Actions, onRequestAccess: () -> Unit) {
    if (!access.media) item {
        Group(if (access.partial) "ShareZone can only see photos you picked" else "ShareZone can't see your photos and videos") {
            Text("Allow access to all photos and videos so new ones are shared automatically.")
            Button(onClick = onRequestAccess) { Text("Allow access") }
        }
    } else if (problems > 0) item {
        Card({ does.navigate(Screen.Health) }, Modifier.fillMaxWidth()) {
            Column(Modifier.padding(16.dp)) {
                Text(if (problems == 1) "One setting keeps ShareZone from working fully" else "$problems settings keep ShareZone from working fully", style = MaterialTheme.typography.titleMedium)
                Text("Tap to check the setup.", style = MaterialTheme.typography.bodySmall)
            }
        }
    }
    items(zones, key = { it.id }) { z ->
        Card(Modifier.fillMaxWidth().clickable { does.navigate(Screen.Zone(z.id)) }) {
            Column(Modifier.padding(16.dp)) {
                Text(z.name, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleMedium)
                Text(brief(z), style = MaterialTheme.typography.bodySmall)
            }
        }
    }
    if (zones.isEmpty()) item { Text("You're not in a zone yet. Make one and invite others, or open a link that someone sent you.", Modifier.padding(vertical = 12.dp)) }
    item { NewZone(server, open = zones.isEmpty(), busy, does) }
    item { OutlinedButton({ does.navigate(Screen.Link) }, Modifier.fillMaxWidth()) { Text("Open a link from someone's invitation") } }
    item { Status(zones, broken) }
}

private const val SERVER_HELP = "https://github.com/FlanderDev-NSFW/ShareZone#your-own-server"

@Composable
private fun NewZone(server: String, open: Boolean, busy: Boolean, does: Actions) {
    var shown by rememberSaveable { mutableStateOf(open) }
    if (!shown) return OutlinedButton({ shown = true }, Modifier.fillMaxWidth()) { Text("New zone") }
    var name by rememberSaveable { mutableStateOf("") }
    var at by rememberSaveable(server) { mutableStateOf(server) }
    Group("New zone") {
        Field("Name", name, words = true) { name = it }
        Field("Server, for example https://zones.example.org", at, uri = true) { at = it }
        Text("The server passes messages on, and can't read them. You or someone you know runs it.", style = MaterialTheme.typography.bodySmall)
        val open = LocalUriHandler.current
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button({ does.createZone(at, name) }, enabled = !busy && name.isNotBlank() && at.isNotBlank()) { Text("Create") }
            TextButton({ open.openUri(SERVER_HELP) }) { Text("How to set one up") }
        }
    }
}

/** What the user should know or do about a zone. */
fun warnings(z: ZoneRecord): List<String> = if (!z.isIn) emptyList() else listOfNotNull(
    z.notice?.let { "“${z.name}”: $it" },
    "“${z.name}”: your recovery phrase doesn't bring you back into this zone. Make a new one in the settings.".takeIf { z.phraseMissing },
)

/** How it stands with the servers, and whether that's fine. */
fun status(zones: List<ZoneRecord>, ago: (Long) -> String): Pair<Boolean, String>? {
    val inside = zones.filter { it.isIn || it.leaving }
    val away = inside.filter { it.problem != null }
    return when {
        inside.isEmpty() -> null
        away.isNotEmpty() -> {
            val which = if (away.size == inside.size) "" else " for “${away[0].name}”"
            val since = away.mapNotNull { it.lastContact }.minOrNull()?.let { ", last reached ${ago(it)}" }.orEmpty()
            false to "The server$which can't be reached$since. What you share meanwhile is told later."
        }
        inside.any { it.lastContact == null } -> true to "Connecting…"
        else -> true to "Connected: news and questions arrive right away"
    }
}

@Composable
private fun Status(zones: List<ZoneRecord>, broken: List<String>) = Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
    broken.forEach { Text("A zone can't be opened: $it", color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall) }
    zones.flatMap(::warnings).forEach { Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall) }
    status(zones, ::agoText)?.let { (fine, text) ->
        Text(text, color = if (fine) MaterialTheme.colorScheme.onSurfaceVariant else MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
    }
}

// ---------------------------------------------------------------- settings

@Composable
fun SettingsPage(prefs: PrefsRecord?, push: String, me: MeRecord?, zones: List<ZoneRecord>, theme: Theme, over: Over?, does: Actions) {
    val ctx = LocalContext.current
    prefs?.let { SendingCard(it, push, does) }
    ThemeCard(theme) { Look.set(ctx, it) }
    OutlinedButton({ does.navigate(Screen.Health) }, Modifier.fillMaxWidth()) { Text("Check setup") }
    Group("You") {
        me?.let { Text("${it.name}, on “${it.device}”") }
        Text("There is no account: your zones exist only on the devices in them. Your recovery phrase isn't stored anywhere, so keep what you wrote down.", style = MaterialTheme.typography.bodyMedium)
        OutlinedButton({ does.navigate(Screen.NewPhrase) }, Modifier.fillMaxWidth()) { Text("I lost my recovery phrase…", textAlign = TextAlign.Center) }
        OutlinedButton({ does.askStartOver(true) }, Modifier.fillMaxWidth()) { Text("Remove ShareZone's data from this phone…", textAlign = TextAlign.Center) }
    }
    Text("ShareZone ${BuildConfig.VERSION_NAME}", style = MaterialTheme.typography.bodySmall)
    val away = "The server can't be reached, so the others go on seeing this phone in your zones until you or they remove it. Better try again later."
    when (over) {
        Over.Sure -> Ask("Remove ShareZone's data?", overText(zones), "Leave and forget everything", { does.askStartOver(false) }) { does.startOver(false) }
        Over.Unreachable -> Ask("Not everyone knows", away, "Forget everything anyway", { does.askStartOver(false) }) { does.startOver(true) }
        Over.Working -> LinearProgressIndicator(Modifier.fillMaxWidth())
        null -> {}
    }
}

fun overText(zones: List<ZoneRecord>): String {
    val alone = zones.filter { z -> z.isIn && z.people.any { it.me && it.devices.size == 1 } }.joinToString { it.name }
    return "This phone leaves all zones and forgets everything about them. " +
        if (alone.isEmpty()) "Your other devices stay in." else "It is your only device in $alone: you'd be out of it, too. Your files stay."
}

@Composable
fun ThemeCard(theme: Theme, onChoose: (Theme) -> Unit) = Group("Colors") { Choice(Theme.entries.map { it to it.label }, theme, onChoose) }

@Composable
fun SendingCard(p: PrefsRecord, push: String, does: Actions) = Group("Sending and receiving") {
    Text("When another device asks for a file:")
    OneOf(listOf(Policy.OWN_AUTO to "Ask only for other people", Policy.ALWAYS_ASK to "Always ask", Policy.ALWAYS_AUTO to "Never ask"), p.policy) { does.setPrefs(p.copy(policy = it)) }
    Toggle("Don't send files on a metered connection", p.wifiOnly) { does.setPrefs(p.copy(wifiOnly = it)) }
    Toggle("Don't send files when the battery is low", p.pauseOnLowBattery) { does.setPrefs(p.copy(pauseOnLowBattery = it)) }
    Toggle("Remove location data from JPEG photos shared from now on", p.stripGps) { does.setPrefs(p.copy(stripGps = it)) }
    Toggle("Hide my IP address from the people in my zones", p.relayOnly, "Slower: everything goes through the server, still encrypted.") { does.setPrefs(p.copy(relayOnly = it)) }
    HorizontalDivider()
    Text(push, style = MaterialTheme.typography.bodySmall)
    Text("Files you download are saved in ${Files.RECEIVED_DIR}.", style = MaterialTheme.typography.bodySmall)
}
