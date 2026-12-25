package dev.sharezone

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedCard
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.journeyapps.barcodescanner.BarcodeEncoder
import kotlinx.coroutines.delay
import uniffi.sharezone_ffi.PairingRecord
import uniffi.sharezone_ffi.Phase
import uniffi.sharezone_ffi.PhraseQuestion
import uniffi.sharezone_ffi.Purpose
import uniffi.sharezone_ffi.Role
import uniffi.sharezone_ffi.Stage
import uniffi.sharezone_ffi.TransferRecord
import uniffi.sharezone_ffi.ZoneRecord
import uniffi.sharezone_ffi.parseLink

/** Links: making one, opening one, and comparing the code. And questions, which need an answer, too. */

/**
 * For buttons that let someone in or send something: they only count once [what] could be read.
 * Otherwise a card that appears under the finger is answered by accident.
 */
@Composable
fun <T> seen(what: Any, action: () -> T): () -> Unit {
    val since = remember(what) { System.nanoTime() }
    return { if (System.nanoTime() - since > 800_000_000) action() }
}

fun leftFor(until: Long, now: Long): String {
    val left = (until - now).coerceAtLeast(0) / 60_000
    return if (left > 90) "${(left + 30) / 60} hours" else "$left minutes"
}

@Composable
fun PairingCards(pairings: List<PairingRecord>, zones: List<ZoneRecord>, does: Actions) {
    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        pairings.forEach { p -> PairingCard(p, zones.firstOrNull { it.id == p.zoneId }?.name.orEmpty(), does) }
    }
}

@Composable
private fun Framed(color: Color = MaterialTheme.colorScheme.primary, content: @Composable ColumnScope.() -> Unit) =
    OutlinedCard(Modifier.fillMaxWidth(), border = BorderStroke(2.dp, color)) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp), content = content)
    }

@Composable
private fun Title(text: String) = Text(text, style = MaterialTheme.typography.titleMedium)

@Composable
private fun Code(code: String) =
    Text("${code.take(code.length / 2)} ${code.drop(code.length / 2)}", fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.displaySmall)

@Composable
fun PhraseCard(q: PhraseQuestion, does: Actions) = Framed {
    Title("A new recovery phrase")
    Text("It was made on your device “${q.madeOn}”, for ${q.zones.joinToString { "“$it”" }}. Was that you? If not, someone has that device, and it is removed from these zones.")
    Button(seen(q.id) { does.answerPhrase(q.id, true) }, Modifier.fillMaxWidth()) { Text("It was me") }
    OutlinedButton(seen(q.id) { does.answerPhrase(q.id, false) }, Modifier.fillMaxWidth()) { Text("It wasn't me") }
}

@Composable
fun PairingCard(p: PairingRecord, zone: String, does: Actions) {
    val fromHere = p.zoneId != null
    val cancel = { does.cancel(p.id) }
    when (val s = p.stage) {
        is Stage.Waiting -> if (fromHere) Invitation(p, zone, does) else Framed {
            Title("Opening the link…")
            Text("The other side has to have ShareZone running.")
            LinearProgressIndicator(Modifier.fillMaxWidth())
            OutlinedButton(cancel) { Text("Cancel") }
        }
        is Stage.Compare -> if (fromHere) Framed {
            val (head, text) = when (p.purpose) {
                Purpose.DEVICE -> "Is this your device “${s.device}”?" to "It has to show exactly this number:"
                // Who it is comes out only with the phrase.
                Purpose.RECOVER -> "Is this the person you made the link for?" to "Someone opened it on “${s.device}”. Ask them, in person or on the phone, which number they see. It has to be exactly:"
                Purpose.PERSON -> "Is this really ${s.who}?" to "They opened your link on “${s.device}”. Ask ${s.who}, in person or on the phone, which number they see. It has to be exactly:"
            }
            Title(head)
            Text(text)
            Code(s.code)
            Button(seen(p.id to s) { does.confirm(p.id) }, Modifier.fillMaxWidth()) { Text(if (p.purpose == Purpose.DEVICE) "It's the same: let it in" else "It's the same: let them in") }
            OutlinedButton(cancel, Modifier.fillMaxWidth()) { Text("It's different") }
        } else Framed {
            val mine = p.purpose == Purpose.DEVICE
            Title("Compare this number")
            Text(if (mine) "Your other device has to show exactly the same. Confirm it there." else "Tell it to the person who sent you the link, in person or on the phone. They let you in if they see the same.")
            Code(s.code)
            Text(if (mine) "Waiting for your other device…" else "Waiting for them…", style = MaterialTheme.typography.bodySmall)
            OutlinedButton(cancel) { Text("Cancel") }
        }
        is Stage.Working, is Stage.Done -> Framed {
            Title(if (fromHere) "Letting the other side in…" else "Getting the zone…")
            LinearProgressIndicator(Modifier.fillMaxWidth())
        }
        is Stage.Failed -> Framed(MaterialTheme.colorScheme.error) {
            Title("That didn't work")
            Text(s.why, color = MaterialTheme.colorScheme.error)
            OutlinedButton(cancel) { Text("OK") }
        }
    }
}

@Composable
private fun Invitation(p: PairingRecord, zone: String, does: Actions) = Framed {
    val now by produceState(System.currentTimeMillis(), p.id) {
        while (true) {
            delay(30_000)
            value = System.currentTimeMillis()
        }
    }
    val (head, text) = when (p.purpose) {
        Purpose.PERSON -> "Invite someone to “$zone”" to "Send them this link, or let them scan the code. When they open it, you both see a number to compare."
        Purpose.DEVICE -> "Add a device of yours" to "Open this link on your other device, or scan the code with it. It gets all your zones."
        Purpose.RECOVER -> "Bring someone back into “$zone”" to "Send them this link. They open it on their new device, together with their recovery phrase. Their lost devices are removed."
    }
    Title(head)
    Text(text)
    val qr = remember(p.link) { BarcodeEncoder().encodeBitmap(p.link, BarcodeFormat.QR_CODE, 720, 720, mapOf(EncodeHintType.MARGIN to 0)).asImageBitmap() }
    // White around it in dark colors, too: scanners need that.
    Box(Modifier.align(Alignment.CenterHorizontally).background(Color.White, MaterialTheme.shapes.small).padding(16.dp)) { Image(qr, "QR code of the link", Modifier.size(220.dp)) }
    Text("Works once, for ${leftFor(p.until, now)}, and only while ShareZone runs here. It does so in the background, too.", style = MaterialTheme.typography.bodySmall)
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Button({ does.shareLink(p, zone) }) { Text("Send link…") }
        OutlinedButton({ does.copyLink(p, zone) }) { Text("Copy") }
        TextButton({ does.cancel(p.id) }) { Text("Cancel") }
    }
}

/** Requests from others waiting for this user's answer. */
@Composable
fun AskCards(transfers: List<TransferRecord>, does: Actions) {
    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        transfers.filter { it.phase == Phase.Question }.forEach { t ->
            Framed {
                Title("${t.who} wants ${t.name}")
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(seen(t.id) { does.decide(t.id, true) }) { Text("Send") }
                    OutlinedButton(seen(t.id) { does.decide(t.id, false) }) { Text("Decline") }
                }
            }
        }
    }
}

// ---------------------------------------------------------------- pages

/** Opening a link never happens by itself: this page says what it does first. */
@Composable
fun LinkPage(l: LinkForm, busy: Boolean, does: Actions) {
    Text("Paste the link that you were sent, or scan its code.")
    LinkField(l.link) { does.edit(l.copy(link = it)) }
    // Parsing it is Rust's job, which screen tests do without.
    val found = remember(l.link) { runCatching { parseLink(l.link) }.getOrNull() }
    found?.let { LinkAbout(it.purpose, it.server) }
    if (l.needsWords) PhraseField(l.words) { does.edit(l.copy(words = it)) }
    Button(does::openLink, Modifier.fillMaxWidth(), enabled = !busy && l.link.isNotBlank()) { Text("Open") }
}

@Composable
fun LinkAbout(purpose: Purpose, server: String) = Card(Modifier.fillMaxWidth()) {
    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Title(when (purpose) {
            Purpose.PERSON -> "An invitation to a zone"
            Purpose.DEVICE -> "For another device of the same person"
            Purpose.RECOVER -> "For someone who lost their devices"
        })
        Text(when (purpose) {
            Purpose.PERSON -> "You share new photos and files with the people in it, unless you turn that off. Only open it if you know who it's from."
            Purpose.DEVICE -> "This phone gets all zones of the device that made the link. Only open it if you made it yourself."
            Purpose.RECOVER -> "It brings you back into a zone, together with your recovery phrase. Your lost devices are removed from it."
        })
        Text("Server: $server", style = MaterialTheme.typography.bodySmall)
    }
}

@Composable
fun InvitePage(z: ZoneRecord, busy: Boolean, does: Actions) {
    @Composable
    fun choice(text: String, about: String, purpose: Purpose, role: Role = Role.MEMBER) = Card({ does.invite(z.id, purpose, role) }, Modifier.fillMaxWidth(), enabled = !busy) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Title(text)
            Text(about, style = MaterialTheme.typography.bodyMedium)
        }
    }
    Text("Whom do you want to add?", style = MaterialTheme.typography.titleLarge)
    if (z.owner) {
        choice("Someone who shares, too", "They see and share files.", Purpose.PERSON)
        choice("Someone who only looks", "They see and get files, but can't share any.", Purpose.PERSON, Role.VIEWER)
    } else Text("Only owners can invite other people.")
    choice("A device of mine", "It gets all your zones, and files without asking.", Purpose.DEVICE)
    choice("Someone who lost their devices", "They were in this zone and have their recovery phrase.", Purpose.RECOVER)
}
