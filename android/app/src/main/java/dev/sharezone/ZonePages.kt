package dev.sharezone

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import uniffi.sharezone_ffi.PersonRecord
import uniffi.sharezone_ffi.Role
import uniffi.sharezone_ffi.ZoneRecord

/** A zone's people and settings. Its files are in Files.kt. */

fun peopleText(n: Int) = if (n == 1) "only you" else "$n people"

fun daysText(d: Int) = if (d == 1) "1 day" else "$d days"

fun roleText(r: Role) = when (r) {
    Role.OWNER -> "owner"
    Role.MEMBER -> "member"
    Role.VIEWER -> "can only look"
}

fun names(all: List<String>) = if (all.size < 2) all.joinToString() else "${all.dropLast(1).joinToString()} or ${all.last()}"

/** One line about the zone. */
fun about(z: ZoneRecord): String = when {
    z.isIn -> "${peopleText(z.people.size)} · ${when (z.people.firstOrNull { it.me }?.role) {
        Role.OWNER -> "you're an owner"
        Role.MEMBER -> "you're a member"
        else -> "you can look, but not share"
    }} · files stay listed for ${daysText(z.days.toInt())}"
    z.leaving -> "You have left"
    else -> "You're no longer in this zone"
}

/** What the overview says about it. */
fun brief(z: ZoneRecord): String {
    val active = z.people.count { p -> !p.me && p.devices.any { it.here } }
    return when {
        z.leaving && !z.isIn -> "You have left"
        !z.isIn -> "You're no longer in it"
        active > 0 -> "${peopleText(z.people.size)}, $active active now"
        else -> peopleText(z.people.size)
    }
}

fun emptyText(z: ZoneRecord) = when {
    !z.canShare -> "Nothing here yet."
    z.people.size == 1 -> "Nothing here yet, and nobody else either. Choose “Invite” to add people or your other devices."
    else -> "Nothing here yet. New photos, videos and screenshots from everyone's devices show up here. To add something else, share it with ShareZone from another app."
}

@Composable
fun ZoneHead(z: ZoneRecord, does: Actions) = Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
    Text(about(z), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    if (z.isIn) Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Button({ does.navigate(Screen.Invite(z.id)) }) { Text("Invite") }
        OutlinedButton({ does.navigate(Screen.People(z.id)) }) { Text("People") }
        OutlinedButton({ does.navigate(Screen.ZoneSettings(z.id)) }) { Text("Settings") }
    } else Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(if (z.leaving) "The others hear of it as soon as the server can be reached. Then the zone disappears from here."
            else "Someone removed you or this phone. Files you downloaded are still in your Downloads folder.")
            OutlinedButton({ does.forget(z.id) }) { Text("Remove from this list") }
        }
    }
}

@Composable
fun Ask(title: String, text: String, yes: String, onNo: () -> Unit, onYes: () -> Unit) = AlertDialog(
    onDismissRequest = onNo,
    title = { Text(title) },
    text = { Text(text) },
    confirmButton = { TextButton({ onNo(); onYes() }) { Text(yes, color = MaterialTheme.colorScheme.error) } },
    dismissButton = { TextButton(onNo) { Text("Cancel") } },
)

@Composable
fun PeoplePage(z: ZoneRecord, does: Actions) {
    var leaving by remember { mutableStateOf(false) }
    z.people.forEach { Person(z, it, does) }
    OutlinedButton({ leaving = true }) { Text("Leave this zone…") }
    if (leaving) {
        val others = z.people.size > 1
        val lastOwner = z.owner && others && z.people.count { it.role == Role.OWNER } == 1
        val text = when {
            !others -> "Nobody else is in this zone: it's gone when you leave. Your files stay on your devices."
            lastOwner -> "You're the only owner. Without one, nobody can invite or remove people, or change settings, ever again. Better make someone else an owner first."
            else -> "You leave with all your devices, and your files are no longer listed here. To come back, you need a new invitation."
        }
        Ask("Leave “${z.name}”?", text, if (lastOwner) "Leave anyway" else "Leave", { leaving = false }) { does.leave(z.id) }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Person(z: ZoneRecord, p: PersonRecord, does: Actions) = Card(Modifier.fillMaxWidth()) {
    var removing by remember { mutableStateOf(false) }
    var device by remember { mutableStateOf<String?>(null) }
    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text("${p.name} · ${roleText(p.role)}${if (p.me) " (you)" else ""}", style = MaterialTheme.typography.titleMedium)
        if (z.owner && !p.canRemove && !p.me) Text(if (p.removers.isEmpty()) "Started this zone, so nobody can remove them." else "Only ${names(p.removers)} can remove them.", style = MaterialTheme.typography.bodySmall)
        p.devices.forEach { d ->
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                val here = d.isThis || d.here
                Box(Modifier.size(8.dp).background(if (here) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outlineVariant, CircleShape))
                Text(d.name + if (d.isThis) " (this phone)" else if (here) "" else ", not active right now", Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
                if (p.me && !d.isThis) TextButton({ device = d.id }) { Text("Remove…") }
            }
        }
        if (p.canRemove && !p.me) FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            listOf(Role.OWNER to "Make owner", Role.MEMBER to "Make member", Role.VIEWER to "Let only look").filter { it.first != p.role }.forEach { (r, text) ->
                OutlinedButton({ does.setRole(z.id, p.id, r) }) { Text(text) }
            }
            TextButton({ removing = true }) { Text("Remove…") }
        }
    }
    if (removing) Ask("Remove ${p.name}?", "Remove ${p.name} with all their devices? They keep what they have already downloaded, but see nothing new.", "Remove", { removing = false }) { does.removePerson(z.id, p.id, p.name) }
    device?.let { d -> Ask("Remove “${p.devices.firstOrNull { it.id == d }?.name}”?", "Remove it from this zone?", "Remove", { device = null }) { does.removeDevice(z.id, d) } }
}

@Composable
fun Toggle(text: String, on: Boolean, about: String? = null, onChange: (Boolean) -> Unit) = Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
    Column(Modifier.weight(1f)) {
        Text(text)
        if (about != null) Text(about, style = MaterialTheme.typography.bodySmall)
    }
    Switch(on, onChange)
}

@Composable
fun Group(title: String, content: @Composable () -> Unit) = Card(Modifier.fillMaxWidth()) {
    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Text(title, style = MaterialTheme.typography.titleMedium)
        content()
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun <T> Choice(options: List<Pair<T, String>>, chosen: T, onChoose: (T) -> Unit) = SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
    options.forEachIndexed { i, (value, text) ->
        SegmentedButton(value == chosen, { onChoose(value) }, SegmentedButtonDefaults.itemShape(i, options.size)) { Text(text, maxLines = 1) }
    }
}

@Composable
fun ZoneSettingsPage(z: ZoneRecord, does: Actions) {
    Group("On this phone") {
        if (z.canShare) Toggle("Share new files from this phone", z.publish) { does.setPublish(z.id, it) }
        Toggle("Download new files automatically", z.autoPull, "Follows the metered and battery rules.") { does.setAutoPull(z.id, it) }
    }
    Group("For everyone") {
        if (!z.owner) {
            Text("Files stay listed for ${daysText(z.days.toInt())}. Owners can change that.")
            if (z.stripGps) Text("Location data is removed from photos before they are shared.")
            return@Group
        }
        var name by remember(z.name) { mutableStateOf(z.name) }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedTextField(name, { name = it }, Modifier.weight(1f), label = { Text("Name") }, singleLine = true)
            TextButton({ does.rename(z.id, name.trim()) }, enabled = name.isNotBlank() && name.trim() != z.name) { Text("Rename") }
        }
        Text("Files stay listed for")
        Choice(listOf(1, 7, 30).map { it to daysText(it) }, z.days.toInt()) { does.setDays(z.id, it) }
        Toggle("Remove location data from photos before anyone shares them here", z.stripGps) { does.setZoneStripGps(z.id, it) }
    }
}
