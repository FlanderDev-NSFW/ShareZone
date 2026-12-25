package dev.sharezone

import android.view.WindowManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.Checkbox
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import uniffi.sharezone_ffi.PairingRecord
import uniffi.sharezone_ffi.ZoneRecord

/** The first start: who this is, and the recovery phrase. */

/** No screenshots, screen sharing or picture among the recent apps while this is shown. */
@Composable
fun Secret() {
    val window = LocalContext.current.activity()?.window ?: return
    DisposableEffect(window) {
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        onDispose { window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE) }
    }
}

@Composable
fun WelcomeScreen(s: Start, busy: Boolean, pairings: List<PairingRecord>, zones: List<ZoneRecord>, does: Actions) {
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(horizontal = 24.dp).padding(bottom = 24.dp).navigationBarsPadding(),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        // A link was opened: that goes first.
        if (pairings.isNotEmpty()) PairingCards(pairings, zones, does)
        else if (s.phrase != null) PhrasePage(s.phrase, s.written, busy, false, { does.edit(s.copy(written = it)) }, does::begin, { does.edit(s.copy(phrase = null, written = false)) }, does)
        else Ways(s, busy, does)
    }
}

@Composable
private fun Ways(s: Start, busy: Boolean, does: Actions) {
    Text("Welcome to ShareZone", style = MaterialTheme.typography.headlineSmall)
    Text("Share new photos, screenshots and downloads with the people in your zones, end-to-end encrypted and without an account.")
    OneOf(listOf(Way.New to "I'm new here", Way.OtherDevice to "I use it on another device", Way.LostDevices to "I lost my devices"), s.way) { does.edit(s.copy(way = it)) }
    when (s.way) {
        Way.New -> if (s.link.isNotEmpty()) Text("The link you opened comes right after this.", color = MaterialTheme.colorScheme.primary)
        Way.OtherDevice -> Text("On your other device, open any zone, choose “Invite”, then “A device of mine”. All your zones come along.")
        Way.LostDevices -> Text("You need your recovery phrase, and a link from anyone in your zone: “Invite”, then “Someone who lost their devices”.")
    }
    if (s.way != Way.OtherDevice) Field("Your name", s.name, words = true) { does.edit(s.copy(name = it)) }
    Field("This phone's name", s.device, words = true) { does.edit(s.copy(device = it)) }
    if (s.way == Way.LostDevices) PhraseField(s.words) { does.edit(s.copy(words = it)) }
    if (s.way != Way.New) LinkField(s.link) { does.edit(s.copy(link = it)) }
    Text("Only the people in your zones see these names.", style = MaterialTheme.typography.bodySmall)
    Button(does::begin, Modifier.fillMaxWidth(), enabled = !busy) { Text("Continue") }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun PhrasePage(phrase: String, written: Boolean, busy: Boolean, again: Boolean, onWritten: (Boolean) -> Unit, onGo: () -> Unit, onBack: () -> Unit, does: Actions) {
    Secret()
    Text("Your recovery phrase", style = MaterialTheme.typography.headlineSmall)
    Text("Write these twelve words down and keep them somewhere safe. If you ever lose all your devices, they bring you back into your zones.")
    Card(Modifier.fillMaxWidth()) {
        FlowRow(Modifier.padding(16.dp), maxItemsInEachRow = 2, verticalArrangement = Arrangement.spacedBy(8.dp)) {
            phrase.split(" ").forEachIndexed { i, word ->
                Row(Modifier.weight(1f)) {
                    Text("${i + 1}.", Modifier.width(32.dp), color = MaterialTheme.colorScheme.onSurfaceVariant)
                    Text(word, fontFamily = FontFamily.Monospace)
                }
            }
        }
    }
    Text("They are shown only now, and nobody can look them up for you. Whoever has them can take your place, so don't send them to anyone.", style = MaterialTheme.typography.bodyMedium)
    if (again) Text("The old ones go on working for whoever has them.", style = MaterialTheme.typography.bodyMedium)
    Row(Modifier.fillMaxWidth().toggleable(written, role = Role.Checkbox, onValueChange = onWritten).padding(vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Checkbox(written, null)
        Text("I've written them down")
    }
    Button(onGo, Modifier.fillMaxWidth(), enabled = written && !busy) { Text("Continue") }
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedButton({ does.copyPhrase(phrase) }) { Text("Copy") }
        TextButton(onBack) { Text(if (again) "Cancel" else "Back") }
    }
}

// ---------------------------------------------------------------- fields

/** A choice whose texts are too long for [Choice]. */
@Composable
fun <T> OneOf(options: List<Pair<T, String>>, chosen: T, onChoose: (T) -> Unit) = Column {
    options.forEach { (value, text) ->
        Row(Modifier.fillMaxWidth().selectable(value == chosen, role = Role.RadioButton) { onChoose(value) }.padding(vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            RadioButton(value == chosen, null)
            Text(text)
        }
    }
}

@Composable
fun Field(label: String, value: String, words: Boolean = false, uri: Boolean = false, onChange: (String) -> Unit) = OutlinedTextField(
    value, onChange, Modifier.fillMaxWidth(), label = { Text(label) }, singleLine = true,
    keyboardOptions = KeyboardOptions(capitalization = if (words) KeyboardCapitalization.Words else KeyboardCapitalization.None, keyboardType = if (uri) KeyboardType.Uri else KeyboardType.Text),
)

/** Typed in the clear, but keyboards don't learn or suggest anything for passwords. */
@Composable
fun PhraseField(value: String, onChange: (String) -> Unit) {
    Secret()
    OutlinedTextField(value, onChange, Modifier.fillMaxWidth(), label = { Text("Recovery phrase") }, supportingText = { Text("Twelve words, with spaces between them") }, maxLines = 3,
        keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, keyboardType = KeyboardType.Password))
}

/** With a button to scan it as a QR code. */
@Composable
fun LinkField(value: String, onChange: (String) -> Unit) {
    val scan = rememberLauncherForActivityResult(ScanContract()) { r -> r.contents?.let(onChange) }
    OutlinedTextField(value, onChange, Modifier.fillMaxWidth(), label = { Text("Link") }, maxLines = 3, keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, keyboardType = KeyboardType.Uri))
    OutlinedButton({
        scan.launch(ScanOptions().setDesiredBarcodeFormats(ScanOptions.QR_CODE).setPrompt("Scan the code on the other device").setBeepEnabled(false).setOrientationLocked(false))
    }, Modifier.fillMaxWidth()) { Text("Scan the QR code") }
}
