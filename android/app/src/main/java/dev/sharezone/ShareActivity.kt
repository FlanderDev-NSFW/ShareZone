package dev.sharezone

import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.util.Log
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.sharezone_ffi.ZoneRecord
import java.io.File
import java.util.UUID

/**
 * Share-sheet target (DESIGN.md §7.2): pick a zone, and the shared files are copied into the
 * app's storage (so they can still be served after the sending app's URI grant expires) and
 * published to that zone only.
 */
class ShareActivity : ComponentActivity() {
    private var zones by mutableStateOf<List<ZoneRecord>?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val sz = Core.get()
        if (sz == null || !sz.isSignedIn()) {
            Toast.makeText(this, "Set up ShareZone first", Toast.LENGTH_LONG).show()
            finish()
            return
        }
        val uris = sharedUris(intent)
        if (uris.isEmpty()) {
            finish()
            return
        }
        lifecycleScope.launch {
            zones = runCatching { withContext(Dispatchers.IO) { sz.zones() } }.getOrElse {
                Toast.makeText(this@ShareActivity, "Can't reach the server", Toast.LENGTH_LONG).show()
                finish()
                return@launch
            }.filter { it.myRole != "viewer" }
        }
        setContent {
            MaterialTheme(colorScheme = if (isSystemInDarkTheme()) darkColorScheme() else lightColorScheme()) {
                Surface {
                    Column(Modifier.safeDrawingPadding().padding(20.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        Text("Share ${uris.size} file(s) to…", style = MaterialTheme.typography.titleLarge)
                        val list = zones
                        when {
                            list == null -> Text("Loading zones…")
                            list.isEmpty() -> Text("You're not a member of any zone you can share to.")
                            else -> list.forEach { z ->
                                Card(Modifier.fillMaxWidth().clickable { share(z.id, uris) }) {
                                    Text(z.name, Modifier.padding(16.dp), style = MaterialTheme.typography.titleMedium)
                                }
                            }
                        }
                        TextButton(onClick = ::finish) { Text("Cancel") }
                    }
                }
            }
        }
    }

    @Suppress("DEPRECATION")
    private fun sharedUris(i: Intent): List<Uri> = when (i.action) {
        Intent.ACTION_SEND -> listOfNotNull(
            if (Build.VERSION.SDK_INT >= 33) i.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java) else i.getParcelableExtra(Intent.EXTRA_STREAM),
        )
        Intent.ACTION_SEND_MULTIPLE ->
            (if (Build.VERSION.SDK_INT >= 33) i.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java) else i.getParcelableArrayListExtra(Intent.EXTRA_STREAM))
                ?: emptyList()
        else -> emptyList()
    }

    private fun share(zone: String, uris: List<Uri>) {
        val sz = Core.require()
        lifecycleScope.launch {
            val ok = withContext(Dispatchers.IO) {
                val dir = File(filesDir, "shared").apply { mkdirs() }
                uris.count { uri ->
                    val dest = File(dir, UUID.randomUUID().toString())
                    runCatching {
                        var name = "shared-file"
                        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                            if (c.moveToFirst() && !c.isNull(0)) name = c.getString(0)
                        }
                        val mime = contentResolver.getType(uri) ?: "application/octet-stream"
                        val input = contentResolver.openInputStream(uri) ?: error("provider returned no stream")
                        input.use { dest.outputStream().use { out -> it.copyTo(out) } }
                        if (!sz.addSharedFile(dest.path, name, mime, zone, MediaScanner.thumbnail(this@ShareActivity, uri))) {
                            dest.delete() // already shared to this zone from here
                        }
                    }.onFailure {
                        dest.delete()
                        // The class only: messages can carry paths and file names.
                        Log.w("SZ.Share", "share failed: ${it.javaClass.simpleName}")
                    }.isSuccess
                }
            }
            Work.syncSoon(this@ShareActivity)
            Toast.makeText(this@ShareActivity, if (ok == uris.size) "Shared" else "Shared $ok of ${uris.size}", Toast.LENGTH_SHORT).show()
            finish()
        }
    }
}
