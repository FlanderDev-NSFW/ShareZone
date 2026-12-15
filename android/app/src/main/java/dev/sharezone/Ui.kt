package dev.sharezone

import android.content.Intent
import android.graphics.BitmapFactory
import android.text.format.DateUtils
import android.text.format.Formatter
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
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
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.google.zxing.BarcodeFormat
import com.journeyapps.barcodescanner.BarcodeEncoder
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import androidx.activity.compose.rememberLauncherForActivityResult
import uniffi.sharezone_ffi.MemberRecord
import uniffi.sharezone_ffi.EntryRecord
import uniffi.sharezone_ffi.TransferPrefsRecord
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
            vm.message.value = null
        }
    }
    val zones by vm.zones.collectAsStateWithLifecycle()
    val title = when (val s = screen) {
        is Screen.Zone -> zones.firstOrNull { it.id == s.id }?.name ?: "Zone"
        Screen.Devices -> "My devices"
        Screen.Health -> "Check setup"
        else -> "ShareZone"
    }
    Scaffold(
        topBar = {
            Column {
                TopAppBar(
                    title = { Text(title) },
                    navigationIcon = {
                        if (screen is Screen.Zone || screen == Screen.Devices || screen == Screen.Health) TextButton(onClick = vm::back) { Text("Back") }
                    },
                    actions = {
                        if (screen == Screen.Home) {
                            TextButton(onClick = { vm.navigate(Screen.Devices) }) { Text("Devices") }
                            TextButton(onClick = vm::refresh) { Text("Sync") }
                        }
                    },
                )
                if (busy) LinearProgressIndicator(Modifier.fillMaxWidth()) else Spacer(Modifier.height(4.dp))
            }
        },
        snackbarHost = { SnackbarHost(snack) },
    ) { pad ->
        Box(Modifier.padding(pad).fillMaxSize().imePadding()) {
            when (val s = screen) {
                Screen.Setup -> SetupScreen(vm)
                Screen.Connecting -> ConnectingScreen(vm)
                Screen.Pending -> PendingScreen(vm)
                Screen.Home -> HomeScreen(vm, onRequestAccess)
                is Screen.Zone -> ZoneScreen(vm, s.id)
                Screen.Devices -> DevicesScreen(vm)
                Screen.Health -> HealthScreen(vm, onRequestAccess)
            }
        }
    }
}

// ---------------------------------------------------------------- setup

@Composable
fun SetupScreen(vm: AppViewModel) {
    var server by rememberSaveable { mutableStateOf(Core.server() ?: BuildConfig.DEFAULT_SERVER) }
    var mode by rememberSaveable { mutableStateOf(0) }
    var invite by rememberSaveable { mutableStateOf("") }
    var user by rememberSaveable { mutableStateOf("") }
    var pw by rememberSaveable { mutableStateOf("") }
    val busy by vm.busy.collectAsStateWithLifecycle()
    Column(Modifier.padding(24.dp).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Text("Share your recent photos, videos and downloads between your devices, end-to-end encrypted.", style = MaterialTheme.typography.bodyLarge)
        SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
            listOf("Sign in", "I have an invite").forEachIndexed { i, label ->
                SegmentedButton(selected = mode == i, onClick = { mode = i }, shape = SegmentedButtonDefaults.itemShape(i, 2)) { Text(label) }
            }
        }
        OutlinedTextField(server, { server = it }, label = { Text("Server") }, singleLine = true, modifier = Modifier.fillMaxWidth(),
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri))
        if (mode == 1) {
            OutlinedTextField(invite, { invite = it }, label = { Text("Invite") }, modifier = Modifier.fillMaxWidth(), maxLines = 4)
        }
        OutlinedTextField(user, { user = it.lowercase() }, label = { Text("Username") }, singleLine = true, modifier = Modifier.fillMaxWidth())
        OutlinedTextField(pw, { pw = it }, label = { Text(if (mode == 1) "Choose a password (10+ characters)" else "Password") }, singleLine = true,
            visualTransformation = PasswordVisualTransformation(), modifier = Modifier.fillMaxWidth(),
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password))
        Button(
            enabled = !busy && server.isNotBlank() && user.isNotBlank() && pw.isNotBlank() && (mode == 0 || invite.isNotBlank()),
            onClick = { if (mode == 0) vm.signIn(server, user, pw) else vm.redeem(server, invite, user, pw) },
            modifier = Modifier.fillMaxWidth(),
        ) { Text(if (mode == 0) "Sign in" else "Create account") }
    }
}

/** Signed in, waiting for the server's first answer. Nothing to fill in here. */
@Composable
fun ConnectingScreen(vm: AppViewModel) {
    val unreachable by vm.unreachable.collectAsStateWithLifecycle()
    Column(Modifier.padding(24.dp).fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        if (!unreachable) {
            Text("Connecting…", style = MaterialTheme.typography.bodyLarge)
        } else {
            Text("Can't reach the server", style = MaterialTheme.typography.headlineSmall)
            Text("You're still signed in to ${Core.server() ?: "your server"}. ShareZone keeps trying and opens as soon as it answers.")
            Button(onClick = vm::start) { Text("Try again now") }
            TextButton(onClick = vm::askSignOut) { Text("Sign out of this device") }
        }
    }
    SignOutDialog(vm)
}

@Composable
fun PendingScreen(vm: AppViewModel) {
    val sz = Core.get() ?: return
    val qr = remember { BarcodeEncoder().encodeBitmap(sz.linkQrPayload(), BarcodeFormat.QR_CODE, 640, 640).asImageBitmap() }
    Column(Modifier.padding(24.dp).fillMaxWidth().verticalScroll(rememberScrollState()), horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(16.dp)) {
        Text("Approve this device", style = MaterialTheme.typography.headlineSmall)
        Text("On a device you already use ShareZone on, open Devices and scan this code. Or compare the number below with the one shown there.")
        Box(Modifier.background(androidx.compose.ui.graphics.Color.White).padding(12.dp)) {
            Image(qr, "Device QR code", Modifier.size(260.dp))
        }
        Text(sz.linkCode().chunked(3).joinToString(" "), fontFamily = FontFamily.Monospace, fontSize = 34.sp)
        // Compared on devices that can't scan (the desktop app): far harder to forge than the code.
        Text("Fingerprint ${sz.fingerprint()}", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodyMedium)
        Text("Waiting for approval…", style = MaterialTheme.typography.bodySmall)
        Text("No signed-in device left? Ask whoever runs your server to reset your devices, then sign in again.", style = MaterialTheme.typography.bodySmall)
        // Not approved yet, so nothing depends on the server hearing of it.
        TextButton(onClick = { vm.signOut(anyway = true) }) { Text("Cancel and sign out") }
    }
}

// ---------------------------------------------------------------- home

@Composable
fun HomeScreen(vm: AppViewModel, onRequestAccess: () -> Unit) {
    val zones by vm.zones.collectAsStateWithLifecycle()
    val access by vm.access.collectAsStateWithLifecycle()
    val health by vm.health.collectAsStateWithLifecycle()
    var creating by remember { mutableStateOf(false) }
    LazyColumn(Modifier.fillMaxSize().padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        if (!access.media) item {
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(if (access.partial) "ShareZone can only see photos you picked" else "ShareZone can't see your photos and videos",
                        style = MaterialTheme.typography.titleMedium)
                    Text("Allow access to all photos and videos so new ones are shared automatically.")
                    Button(onClick = onRequestAccess) { Text("Allow access") }
                }
            }
        }
        val problems = health?.problems ?: 0
        if (access.media && problems > 0) item {
            Card(Modifier.fillMaxWidth().clickable { vm.navigate(Screen.Health) }) {
                Column(Modifier.padding(16.dp)) {
                    Text("$problems setting(s) keep ShareZone from working fully", style = MaterialTheme.typography.titleMedium)
                    Text("Tap to check the setup.", style = MaterialTheme.typography.bodySmall)
                }
            }
        }
        item { AskCards(vm) }
        item { IdentityCards(vm) }
        items(zones, key = { it.id }) { z -> ZoneCard(z) { vm.navigate(Screen.Zone(z.id)) } }
        if (zones.isEmpty()) item {
            Text("No zones yet. Create one, or ask someone to invite you to theirs.", Modifier.padding(vertical = 24.dp))
        }
        item {
            OutlinedButton(onClick = { creating = true }, modifier = Modifier.fillMaxWidth()) { Text("New zone") }
            TextButton(onClick = vm::askSignOut) { Text("Sign out of this device") }
        }
    }
    SignOutDialog(vm)
    if (creating) {
        var name by remember { mutableStateOf("") }
        AlertDialog(
            onDismissRequest = { creating = false },
            title = { Text("New zone") },
            text = { OutlinedTextField(name, { name = it }, label = { Text("Name") }, singleLine = true) },
            confirmButton = { TextButton(enabled = name.isNotBlank(), onClick = { creating = false; vm.createZone(name) }) { Text("Create") } },
            dismissButton = { TextButton(onClick = { creating = false }) { Text("Cancel") } },
        )
    }
}

@Composable
fun SignOutDialog(vm: AppViewModel) {
    val q = vm.signOutQuestion.collectAsStateWithLifecycle().value ?: return
    val dismiss = { vm.signOutQuestion.value = null }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text(if (q == SignOut.Offline) "Can't reach the server" else "Sign out?") },
        text = {
            Text(when (q) {
                SignOut.Checking -> "Checking your other devices…"
                SignOut.Normal -> "This phone is removed from your devices and ShareZone's data on it deleted. To come back, one of your other devices has to approve it."
                SignOut.OnlyDevice -> "This is your only device. You can sign in again later, but other people in your zones then have to confirm you, and what is listed in zones where you're alone is lost (the files stay). To avoid that, sign in on another device first."
                SignOut.Offline -> "The server would go on counting this phone as your device. If you have no other one, you couldn't sign in again without help from whoever runs the server. Better try again later."
            })
        },
        confirmButton = {
            TextButton(enabled = q != SignOut.Checking, onClick = { vm.signOut(anyway = q == SignOut.Offline) }) {
                Text(if (q == SignOut.Offline) "Sign out anyway" else "Sign out")
            }
        },
        dismissButton = { TextButton(onClick = dismiss) { Text("Cancel") } },
    )
}

/** Members who started over with new devices: trusted only after comparing fingerprints. */
@Composable
fun IdentityCards(vm: AppViewModel) {
    val identities by vm.identities.collectAsStateWithLifecycle()
    val zones by vm.zones.collectAsStateWithLifecycle()
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        identities.forEach { n ->
            // Only people this user still shares a zone with.
            val name = zones.flatMap { it.members }.firstOrNull { it.userId == n.userId }?.username ?: return@forEach
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("Is this really $name?", style = MaterialTheme.typography.titleMedium)
                    Text("$name signed in on a new device, and all their earlier ones are gone. Until you confirm it, it gets nothing from you. " +
                        "Ask $name, in person or on the phone, for the account fingerprint under Devices. It must be exactly:")
                    Text(n.fingerprint, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.titleMedium)
                    if (n.skipped > 0u) Text("They started over more than once. This also accepts ${n.skipped} earlier device(s) of theirs that you never confirmed, for changes made back then.",
                        style = MaterialTheme.typography.bodySmall)
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(onClick = { vm.confirmIdentity(n) }) { Text("It's the same") }
                        OutlinedButton(onClick = { vm.laterIdentity(n) }) { Text("Not now") }
                    }
                }
            }
        }
    }
}

@Composable
fun ZoneCard(z: ZoneRecord, onClick: () -> Unit) {
    Card(Modifier.fillMaxWidth().clickable(onClick = onClick)) {
        Column(Modifier.padding(16.dp)) {
            Text(z.name, style = MaterialTheme.typography.titleMedium)
            val pending = if (z.pendingMembers.isNotEmpty()) " · ${z.pendingMembers.size} waiting to join" else ""
            Text("${z.members.size} member(s) · you are ${z.myRole}$pending", style = MaterialTheme.typography.bodySmall)
        }
    }
}

// ---------------------------------------------------------------- zone

/** Members, roles, name, expiry and location stripping of a zone; owners can change them. */
@Composable
fun ZoneAdmin(vm: AppViewModel, zone: ZoneRecord, owner: Boolean) {
    val me = vm.userId
    var renaming by remember { mutableStateOf(false) }
    var name by remember(zone.name) { mutableStateOf(zone.name) }
    var removing by remember { mutableStateOf<MemberRecord?>(null) }
    Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (owner && renaming) {
            OutlinedTextField(name, { name = it }, label = { Text("Zone name") }, singleLine = true)
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Button(enabled = name.isNotBlank(), onClick = { renaming = false; vm.renameZone(zone.id, name.trim()) }) { Text("Rename") }
                TextButton(onClick = { renaming = false; name = zone.name }) { Text("Cancel") }
            }
        } else if (owner) TextButton(onClick = { renaming = true }) { Text("Rename zone") }
        zone.members.forEach { m ->
            Text("${m.username}${if (m.userId == me) " (you)" else ""} · ${m.role}", style = MaterialTheme.typography.bodyMedium)
            if (owner && m.userId != me) Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                listOf("owner", "member", "viewer").filter { it != m.role }.forEach { r ->
                    OutlinedButton(onClick = { vm.setRole(zone.id, m.userId, r) }) { Text("Make $r", style = MaterialTheme.typography.labelSmall) }
                }
                TextButton(onClick = { removing = m }) { Text("Remove", style = MaterialTheme.typography.labelSmall) }
            }
        }
        HorizontalDivider()
        Text("Entries expire after ${zone.expiryDays} days.")
        if (owner) Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
            listOf(1, 7, 30).forEach { d -> OutlinedButton(onClick = { vm.setExpiry(zone.id, d) }) { Text("${d}d") } }
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("Remove location from everyone's photos", Modifier.weight(1f))
            Switch(zone.stripGps, { vm.setZoneStripGps(zone.id, it) }, enabled = owner)
        }
    }
    removing?.let { m ->
        AlertDialog(
            onDismissRequest = { removing = null },
            title = { Text("Remove ${m.username}?") },
            text = { Text("They can't see new entries any more; the zone's key is changed. What they already downloaded stays with them.") },
            confirmButton = { TextButton(onClick = { removing = null; vm.removeMember(zone.id, m.userId) }) { Text("Remove") } },
            dismissButton = { TextButton(onClick = { removing = null }) { Text("Cancel") } },
        )
    }
}

@Composable
fun ZoneScreen(vm: AppViewModel, zoneId: String) {
    val ctx = LocalContext.current
    val zones by vm.zones.collectAsStateWithLifecycle()
    val entries by vm.entries.collectAsStateWithLifecycle()
    val publish by vm.publish.collectAsStateWithLifecycle()
    val transfers by vm.transfers.collectAsStateWithLifecycle()
    val autoPull by vm.autoPull.collectAsStateWithLifecycle()
    val zone = zones.firstOrNull { it.id == zoneId }
    val owner = zone?.myRole == "owner"
    var showSettings by remember { mutableStateOf(false) }
    val visible = entries.filter { it.problem == null }
    LazyVerticalGrid(GridCells.Adaptive(110.dp), Modifier.fillMaxSize().padding(horizontal = 12.dp), horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp)) {
        item(span = { GridItemSpan(maxLineSpan) }) {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                AskCards(vm)
                IdentityCards(vm)
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Share new files from this device", Modifier.weight(1f))
                    Switch(publish, { vm.setPublish(zoneId, it) })
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        Text("Download new files automatically")
                        Text("While ShareZone is open or stay-connected mode is on; follows the Wi-Fi and battery rules.", style = MaterialTheme.typography.bodySmall)
                    }
                    Switch(autoPull, { vm.setAutoPull(zoneId, it) })
                }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (zone?.myRole != "viewer") OutlinedButton(onClick = {
                        vm.invite(zoneId, "member") { text ->
                            ctx.startActivity(Intent.createChooser(Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text), "Send invite"))
                        }
                    }) { Text("Invite") }
                    OutlinedButton(onClick = { showSettings = true }) { Text("Members") }
                }
                zone?.pendingMembers?.takeIf { owner && it.isNotEmpty() }?.forEach { p ->
                    Card(Modifier.fillMaxWidth()) {
                        Row(Modifier.padding(12.dp), verticalAlignment = Alignment.CenterVertically) {
                            Text("${p.username} wants to join as ${p.role}", Modifier.weight(1f))
                            Button(onClick = { vm.admit(zoneId, p.userId, p.role) }) { Text("Admit") }
                        }
                    }
                }
                val hidden = entries.size - visible.size
                if (hidden > 0) Text("$hidden item(s) can't be shown yet (waiting for a key or from an unverified device).", style = MaterialTheme.typography.bodySmall)
                if (visible.isEmpty()) Text("Nothing here yet. New photos, videos and screenshots from members' devices show up here.",
                    Modifier.padding(vertical = 24.dp))
            }
        }
        items(visible, key = { it.id }) { e ->
            // The latest transfer of this entry to this device, if any.
            val t = transfers.firstOrNull { it.entryId == e.id && it.direction == "receive" }
            EntryTile(e, t, onClick = {
                when {
                    e.mine -> {}
                    t != null && !t.isFinal() -> vm.cancelTransfer(t.requestId)
                    e.downloaded != null -> vm.open(e)
                    else -> vm.download(e)
                }
            })
        }
    }
    if (showSettings && zone != null) {
        AlertDialog(
            onDismissRequest = { showSettings = false },
            title = { Text(zone.name) },
            text = { ZoneAdmin(vm, zone, owner) },
            confirmButton = { TextButton(onClick = { showSettings = false }) { Text("Close") } },
        )
    }
}

fun TransferRecord.isFinal() = phase == "done" || phase == "failed"

/** Requests from other users waiting for this user's answer. */
@Composable
fun AskCards(vm: AppViewModel) {
    val transfers by vm.transfers.collectAsStateWithLifecycle()
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        transfers.filter { it.phase == "ask" }.forEach { t ->
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text("${t.peer.ifBlank { "Someone" }} wants ${t.name}", style = MaterialTheme.typography.titleSmall)
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(onClick = { vm.decide(t.requestId, true) }) { Text("Send") }
                        OutlinedButton(onClick = { vm.decide(t.requestId, false) }) { Text("Decline") }
                    }
                }
            }
        }
    }
}

@Composable
fun EntryTile(e: EntryRecord, t: TransferRecord?, onClick: () -> Unit) {
    val ctx = LocalContext.current
    val bmp = remember(e.id) { e.thumb?.let { BitmapFactory.decodeByteArray(it, 0, it.size)?.asImageBitmap() } }
    Column(Modifier.clickable(enabled = !e.mine, onClick = onClick)) {
        Surface(Modifier.fillMaxWidth().aspectRatio(1f), color = MaterialTheme.colorScheme.surfaceVariant, shape = MaterialTheme.shapes.small) {
            if (bmp != null) Image(bmp, e.name, contentScale = ContentScale.Crop)
            else Box(contentAlignment = Alignment.Center) { Text((e.kind ?: "file").replace('_', ' '), style = MaterialTheme.typography.labelMedium) }
        }
        Text(e.name ?: "?", maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelMedium)
        val who = if (e.mine) "this device" else Formatter.formatShortFileSize(ctx, e.size.toLong())
        Text("${DateUtils.getRelativeTimeSpanString(e.createdAt)} · $who", maxLines = 1, style = MaterialTheme.typography.labelSmall)
        when {
            e.mine -> {}
            t != null && t.phase == "transferring" && t.total > 0uL -> {
                LinearProgressIndicator(progress = { (t.done.toDouble() / t.total.toDouble()).toFloat() }, modifier = Modifier.fillMaxWidth())
                Text("Receiving · tap to stop", style = MaterialTheme.typography.labelSmall)
            }
            t != null && !t.isFinal() -> {
                LinearProgressIndicator(Modifier.fillMaxWidth())
                Text(t.detail ?: "Asking…", maxLines = 2, style = MaterialTheme.typography.labelSmall)
            }
            e.downloaded != null -> Text("On this phone · tap to open", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.primary)
            t != null && t.phase == "failed" -> Text("Failed · tap to retry", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.error)
            else -> Text("Tap to download", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.primary)
        }
    }
}

// ---------------------------------------------------------------- devices

@Composable
fun DevicesScreen(vm: AppViewModel) {
    val devices by vm.devices.collectAsStateWithLifecycle()
    val scan = rememberLauncherForActivityResult(ScanContract()) { r -> r.contents?.let { vm.approve(it, "New device") } }
    var confirm by remember { mutableStateOf<String?>(null) }
    val prefs by vm.prefs.collectAsStateWithLifecycle()
    val push by vm.pushStatus.collectAsStateWithLifecycle()
    val account by vm.accountFingerprint.collectAsStateWithLifecycle()
    LazyColumn(Modifier.fillMaxSize().padding(horizontal = 16.dp).navigationBarsPadding(), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        item { OutlinedButton(onClick = { vm.navigate(Screen.Health) }, modifier = Modifier.fillMaxWidth()) { Text("Check setup") } }
        prefs?.let { p -> item { SendingCard(p, push, vm) } }
        item {
            Button(onClick = {
                scan.launch(ScanOptions().setDesiredBarcodeFormats(ScanOptions.QR_CODE).setPrompt("Scan the code on the new device").setBeepEnabled(false))
            }, modifier = Modifier.fillMaxWidth()) { Text("Scan a new device's code") }
        }
        account?.let { fp ->
            item {
                Card(Modifier.fillMaxWidth()) {
                    Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Text("Account fingerprint", style = MaterialTheme.typography.titleMedium)
                        Text(fp, fontFamily = FontFamily.Monospace)
                        Text("The same on all your devices. If you ever start over without any of them, people in your zones ask you for it.", style = MaterialTheme.typography.bodySmall)
                    }
                }
            }
        }
        items(devices, key = { it.id }) { d ->
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text(d.name + if (d.isThisDevice) " (this device)" else "", style = MaterialTheme.typography.titleMedium)
                    Text("${d.platform} · ${d.state}" + if (d.state == "active" && !d.trusted) " · unverified" else "", style = MaterialTheme.typography.bodySmall)
                    if (d.state == "pending") {
                        Text("Code: ${d.linkCode.chunked(3).joinToString(" ")}", fontFamily = FontFamily.Monospace)
                        Text("Fingerprint: ${d.fingerprint}", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                        Button(onClick = { confirm = d.id }) { Text("Approve after comparing the code") }
                    } else if (!d.isThisDevice && d.state == "active") {
                        TextButton(onClick = { vm.revoke(d.id) }) { Text("Revoke") }
                    }
                }
            }
        }
    }
    confirm?.let { id ->
        val d = devices.firstOrNull { it.id == id }
        AlertDialog(
            onDismissRequest = { confirm = null },
            title = { Text("Approve ${d?.name}?") },
            text = { Text("Only approve if the new device shows exactly ${d?.linkCode?.chunked(3)?.joinToString(" ")} and the fingerprint ${d?.fingerprint}. Scanning its QR code is safer.") },
            confirmButton = { TextButton(onClick = { confirm = null; vm.approve(id, d?.name ?: "Device") }) { Text("Approve") } },
            dismissButton = { TextButton(onClick = { confirm = null }) { Text("Cancel") } },
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SendingCard(p: TransferPrefsRecord, push: String, vm: AppViewModel) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("Sending files from this phone", style = MaterialTheme.typography.titleMedium)
            Text("When another device asks for a file:", style = MaterialTheme.typography.bodySmall)
            val options = listOf("own_auto" to "Ask others", "always_ask" to "Always ask", "always_auto" to "Never ask")
            SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
                options.forEachIndexed { i, (key, label) ->
                    SegmentedButton(
                        selected = p.policy == key,
                        onClick = { vm.setPrefs(p.copy(policy = key)) },
                        shape = SegmentedButtonDefaults.itemShape(i, options.size),
                    ) { Text(label, maxLines = 1) }
                }
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Only on Wi-Fi", Modifier.weight(1f))
                Switch(p.wifiOnly, { vm.setPrefs(p.copy(wifiOnly = it)) })
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Not when the battery is low", Modifier.weight(1f))
                Switch(p.pauseOnLowBattery, { vm.setPrefs(p.copy(pauseOnLowBattery = it)) })
            }
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("Remove location from photos")
                    Text("GPS data is taken out of JPEG photos this phone shares from now on.", style = MaterialTheme.typography.bodySmall)
                }
                Switch(p.stripGps, { vm.setPrefs(p.copy(stripGps = it)) })
            }
            HorizontalDivider()
            Text(push, style = MaterialTheme.typography.bodySmall)
            TextButton(onClick = vm::setUpPush) { Text("Set up wake-ups again") }
        }
    }
}
