package dev.sharezone

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.media.ThumbnailUtils
import android.net.Uri
import android.text.format.DateUtils
import android.text.format.Formatter
import android.util.Size
import androidx.activity.compose.BackHandler
import androidx.annotation.DrawableRes
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChanged
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.sharezone_ffi.FileRecord
import uniffi.sharezone_ffi.Phase
import uniffi.sharezone_ffi.TransferRecord
import uniffi.sharezone_ffi.ZoneRecord
import java.io.File
import kotlin.math.abs
import kotlin.math.max

/** The files of a zone: a row each, and the gallery that opens over them. */

/** What can be done with a file; the view model does it. */
class FileActions(
    val download: (FileRecord) -> Unit = {},
    val stop: (TransferRecord) -> Unit = {},
    val open: (FileRecord) -> Unit = {},
    val share: (FileRecord) -> Unit = {},
    val unshare: (FileRecord) -> Unit = {},
)

/** The file on this phone, if other apps can be given access to it; `local` may also be a path in the app's storage. */
fun FileRecord.sharedUri(): String? = local?.takeIf { it.startsWith("content://") }

/** The latest download of this file, if any. */
fun List<TransferRecord>.of(e: FileRecord) = firstOrNull { it.fileId == e.id && it.phase != Phase.Question }

private val TransferRecord.failed get() = phase is Phase.Failed

fun kindText(e: FileRecord): String = when (e.kind) {
    "photo" -> "Photo"
    "video" -> "Video"
    "screenshot" -> "Screenshot"
    "screen_recording" -> "Screen recording"
    else -> {
        val name = e.name
        val dot = name.lastIndexOf('.')
        if (dot > 0 && name.length - dot - 1 in 1..5) "${name.substring(dot + 1).uppercase()} file" else "File"
    }
}

fun leftText(expiresAt: Long, now: Long = System.currentTimeMillis()): String {
    val h = max(0, expiresAt - now) / 3_600_000
    return when {
        h < 1 -> "expires within the hour"
        h < 48 -> "expires in $h h"
        else -> "expires in ${h / 24} days"
    }
}

private fun dateText(ctx: Context, ms: Long) =
    DateUtils.formatDateTime(ctx, ms, DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_TIME or DateUtils.FORMAT_SHOW_YEAR or DateUtils.FORMAT_ABBREV_ALL)

fun agoText(at: Long): String = if (System.currentTimeMillis() - at < 60_000) "just now" else DateUtils.getRelativeTimeSpanString(at).toString()

private fun fromText(e: FileRecord) = if (e.mine) "this phone" else e.from + if (e.here) "" else ", not active right now"

/** The files of a zone, below what there is to say about it. */
fun LazyListScope.zoneItems(z: ZoneRecord, files: List<FileRecord>, transfers: List<TransferRecord>, actions: FileActions, does: Actions, onView: (String) -> Unit) {
    item { ZoneHead(z, does) }
    if (files.isEmpty() && z.isIn) item { Text(emptyText(z), Modifier.padding(vertical = 16.dp)) }
    items(files, key = { it.id }) { f -> FileRow(f, transfers.of(f), actions) { onView(f.id) } }
}

@Composable
private fun rememberThumb(e: FileRecord) = remember(e.id, e.thumb != null) { e.thumb?.let { BitmapFactory.decodeByteArray(it, 0, it.size)?.asImageBitmap() } }

@Composable
fun FileRow(e: FileRecord, t: TransferRecord?, actions: FileActions, onView: () -> Unit) {
    val ctx = LocalContext.current
    val thumb = rememberThumb(e)
    val name = e.name
    Card(Modifier.fillMaxWidth()) {
        Row(Modifier.clickable(onClickLabel = "View", onClick = onView).padding(8.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Surface(Modifier.size(72.dp), color = MaterialTheme.colorScheme.surfaceContainerLow, shape = MaterialTheme.shapes.small) {
                if (thumb != null) Image(thumb, null, contentScale = ContentScale.Crop)
                else Box(contentAlignment = Alignment.Center) { Text(kindText(e), style = MaterialTheme.typography.labelSmall) }
            }
            Column(Modifier.weight(1f)) {
                Text(name, maxLines = 1, overflow = TextOverflow.MiddleEllipsis, style = MaterialTheme.typography.titleSmall)
                Text("${kindText(e)} · ${Formatter.formatShortFileSize(ctx, e.size.toLong())}", maxLines = 1, style = MaterialTheme.typography.bodySmall)
                if (t != null && !t.failed) TransferProgress(t)
                else {
                    Text(fromText(e), maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodySmall)
                    if (t?.failed == true && e.local == null) Text("Download failed", maxLines = 1, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                    else Text("${agoText(e.sharedAt)} · ${leftText(e.expiresAt)}", maxLines = 1, style = MaterialTheme.typography.bodySmall)
                }
            }
            when {
                t != null && !t.failed -> RowButton(R.drawable.ic_close, "Stop downloading $name") { actions.stop(t) }
                e.sharedUri() != null -> RowButton(R.drawable.ic_open, "Open $name") { actions.open(e) }
                !e.mine -> RowButton(R.drawable.ic_download, "Download $name") { actions.download(e) }
            }
        }
    }
}

@Composable
private fun RowButton(@DrawableRes icon: Int, what: String, onClick: () -> Unit) =
    FilledTonalIconButton(onClick) { Icon(painterResource(icon), what) }

@Composable
private fun TransferProgress(t: TransferRecord) {
    val ctx = LocalContext.current
    if (t.phase == Phase.Moving && t.total > 0uL) {
        Text("${Formatter.formatShortFileSize(ctx, t.done.toLong())} of ${Formatter.formatShortFileSize(ctx, t.total.toLong())}", style = MaterialTheme.typography.bodySmall)
        LinearProgressIndicator(progress = { (t.done.toDouble() / t.total.toDouble()).toFloat() }, modifier = Modifier.fillMaxWidth().padding(top = 4.dp))
    } else {
        Text("Asking the other device…", maxLines = 1, style = MaterialTheme.typography.bodySmall)
        LinearProgressIndicator(Modifier.fillMaxWidth().padding(top = 4.dp))
    }
}

// ---------------------------------------------------------------- gallery

/** Longest side of a decoded picture: sharp when zoomed in, without holding a 50 MP photo. */
private const val VIEW_EDGE = 3072

/** The file itself as a picture (a frame, for a video), upright; null if Android can't show it. */
fun loadPicture(ctx: Context, file: String, mime: String): Bitmap? = try {
    val uri = if (file.startsWith("content://")) Uri.parse(file) else null
    when {
        mime.startsWith("video/") -> if (uri != null) ctx.contentResolver.loadThumbnail(uri, Size(1280, 1280), null) else ThumbnailUtils.createVideoThumbnail(File(file), Size(1280, 1280), null)
        !mime.startsWith("image/") -> null
        else -> ImageDecoder.decodeBitmap(if (uri != null) ImageDecoder.createSource(ctx.contentResolver, uri) else ImageDecoder.createSource(File(file))) { d, info, _ ->
            val long = max(info.size.width, info.size.height)
            if (long > VIEW_EDGE) d.setTargetSize(max(1, info.size.width * VIEW_EDGE / long), max(1, info.size.height * VIEW_EDGE / long))
        }
    }
} catch (_: Exception) {
    null // deleted meanwhile, or not a format Android knows
}

private sealed interface Picture {
    data object None : Picture
    data object Loading : Picture
    data class Ready(val bitmap: Bitmap) : Picture
}

/**
 * One file at a time over the whole screen: swipe to turn, pinch or double-tap to zoom, tap to
 * hide the buttons, swipe down or go back to close. Always dark, so nothing competes with the
 * picture. [current] is the id of the open entry; [onTurn] reports a new one.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun Gallery(
    entries: List<FileRecord>,
    transfers: List<TransferRecord>,
    current: String,
    actions: FileActions,
    onTurn: (String) -> Unit,
    onClose: () -> Unit,
    messages: @Composable () -> Unit = {},
) {
    if (entries.isEmpty()) {
        LaunchedEffect(Unit) { onClose() } // the last one expired or was withdrawn
        return
    }
    BackHandler(onBack = onClose)
    val pager = rememberPagerState(entries.indexOfFirst { it.id == current }.coerceAtLeast(0)) { entries.size }
    val list by rememberUpdatedState(entries)
    LaunchedEffect(pager) { snapshotFlow { list.getOrNull(pager.settledPage)?.id }.collect { id -> id?.let(onTurn) } }
    var buttons by rememberSaveable { mutableStateOf(true) }
    var info by rememberSaveable { mutableStateOf(false) }
    var zoomed by remember { mutableStateOf(false) }
    LaunchedEffect(pager.settledPage) { zoomed = false }
    var pulled by remember { mutableFloatStateOf(0f) }
    val closeAt = with(LocalDensity.current) { 120.dp.toPx() }

    MaterialTheme(colorScheme = darkColorScheme()) {
        SystemBarIcons(light = true)
        Surface(Modifier.fillMaxSize(), color = Color.Black, contentColor = Color.White) {
            Box(
                Modifier.fillMaxSize().draggable(
                    rememberDraggableState { pulled = (pulled + it).coerceAtLeast(0f) },
                    Orientation.Vertical,
                    enabled = !zoomed,
                    onDragStopped = { if (pulled > closeAt) onClose() else pulled = 0f },
                ),
            ) {
                HorizontalPager(
                    pager,
                    Modifier.fillMaxSize().graphicsLayer {
                        translationY = pulled
                        alpha = 1f - (pulled / (closeAt * 4)).coerceAtMost(0.6f)
                    },
                    key = { list.getOrNull(it)?.id ?: it },
                    beyondViewportPageCount = 1, // the neighbors are decoded before they're needed
                    userScrollEnabled = !zoomed,
                ) { i ->
                    entries.getOrNull(i)?.let { e ->
                        Page(e, active = i == pager.settledPage, onTap = { buttons = !buttons }, onZoomed = { if (i == pager.settledPage) zoomed = it })
                    }
                }
                val e = entries.getOrNull(pager.currentPage) ?: return@Box
                AnimatedVisibility(buttons, enter = fadeIn(), exit = fadeOut()) {
                    Row(Modifier.fillMaxWidth().background(Color.Black.copy(alpha = 0.6f)).statusBarsPadding().padding(horizontal = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                        IconButton(onClose) { Icon(painterResource(R.drawable.ic_close), "Close") }
                        Column(Modifier.weight(1f).padding(vertical = 8.dp)) {
                            Text(e.name, maxLines = 1, overflow = TextOverflow.MiddleEllipsis, style = MaterialTheme.typography.titleSmall)
                            Text("${pager.currentPage + 1} of ${entries.size}", style = MaterialTheme.typography.bodySmall)
                        }
                        if (e.sharedUri() != null) IconButton({ actions.share(e) }) { Icon(painterResource(R.drawable.ic_share), "Send to another app") }
                        IconButton({ info = true }) { Icon(painterResource(R.drawable.ic_info), "Details") }
                    }
                }
                Column(Modifier.align(Alignment.BottomCenter)) {
                    messages()
                    AnimatedVisibility(buttons, enter = fadeIn(), exit = fadeOut()) { GalleryActions(e, transfers.of(e), actions) }
                }
            }
            if (info) entries.getOrNull(pager.currentPage)?.let { e ->
                ModalBottomSheet(onDismissRequest = { info = false }) { Details(e) }
            }
        }
    }
}

@Composable
private fun GalleryActions(e: FileRecord, t: TransferRecord?, actions: FileActions) {
    val ctx = LocalContext.current
    val size = Formatter.formatShortFileSize(ctx, e.size.toLong())
    Row(
        Modifier.fillMaxWidth().background(Color.Black.copy(alpha = 0.6f)).navigationBarsPadding().padding(horizontal = 16.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Box(Modifier.weight(1f)) {
            when {
                t != null && !t.failed -> Column { TransferProgress(t) }
                t?.failed == true && e.local == null -> Text((t.phase as Phase.Failed).why, maxLines = 3, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                e.local != null -> Text(if (e.mime.startsWith("video/")) "A frame of the video. Open plays it." else "On this phone", style = MaterialTheme.typography.bodySmall)
                e.mine -> Text("No longer on this phone", style = MaterialTheme.typography.bodySmall)
                e.thumb != null -> Text("Small preview. Download it to see it in full.", style = MaterialTheme.typography.bodySmall)
                else -> Text("No preview", style = MaterialTheme.typography.bodySmall)
            }
        }
        if (e.mine) TextButton({ actions.unshare(e) }) { Text("Stop sharing") }
        when {
            t != null && !t.failed -> OutlinedButton({ actions.stop(t) }) { Text("Stop") }
            e.sharedUri() != null -> OutlinedButton({ actions.open(e) }) { Text("Open") }
            !e.mine && e.local == null -> Button({ actions.download(e) }) { Text(if (t?.failed == true) "Try again" else "Download ($size)") }
        }
    }
}

@Composable
private fun Details(e: FileRecord) {
    val ctx = LocalContext.current
    Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(horizontal = 24.dp).padding(bottom = 32.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        listOfNotNull(
            "Name" to e.name,
            "Kind" to "${kindText(e)} · ${e.mime}",
            "Size" to Formatter.formatFileSize(ctx, e.size.toLong()),
            e.takenAt?.let { "Taken" to dateText(ctx, it) },
            "Shared" to "${dateText(ctx, e.sharedAt)} from ${if (e.mine) "this phone" else e.from}",
            "Expires" to dateText(ctx, e.expiresAt),
            if (!e.mine && e.local != null) "On this phone" to Files.RECEIVED_DIR else null,
        ).forEach { (k, v) ->
            Column {
                Text(k, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(v)
            }
        }
    }
}

/** One file in the gallery, zoomable. */
@Composable
private fun Page(e: FileRecord, active: Boolean, onTap: () -> Unit, onZoomed: (Boolean) -> Unit) {
    val ctx = LocalContext.current
    val file = e.local
    val picture by produceState(if (file == null) Picture.None else Picture.Loading, e.id, file) {
        value = if (file == null) Picture.None else withContext(Dispatchers.IO) { loadPicture(ctx, file, e.mime)?.let { Picture.Ready(it) } ?: Picture.None }
    }
    val thumb = rememberThumb(e)
    var scale by remember { mutableFloatStateOf(1f) }
    var offset by remember { mutableStateOf(Offset.Zero) }
    var size by remember { mutableStateOf(IntSize.Zero) }

    /** Scale around [at] (from the center), then move by [pan], keeping the page covered. */
    fun change(zoom: Float, at: Offset, pan: Offset) {
        val s = (scale * zoom).coerceIn(1f, 8f)
        val o = at - (at - offset) * (s / scale) + pan
        val (mx, my) = size.width * (s - 1) / 2 to size.height * (s - 1) / 2
        scale = s
        offset = Offset(o.x.coerceIn(-mx, mx), o.y.coerceIn(-my, my))
        onZoomed(s > 1.01f)
    }
    LaunchedEffect(active) {
        if (!active) {
            scale = 1f
            offset = Offset.Zero
        }
    }
    Box(
        Modifier.fillMaxSize().clipToBounds().onSizeChanged { size = it }
            .pointerInput(Unit) {
                detectTapGestures(
                    onTap = { onTap() },
                    onDoubleTap = { p ->
                        val at = p - Offset(size.width / 2f, size.height / 2f)
                        change(if (scale > 1.01f) 1f / scale else 2.5f, at, Offset.Zero)
                    },
                )
            }
            .pointerInput(Unit) {
                awaitEachGesture {
                    awaitFirstDown(requireUnconsumed = false)
                    var moved = 0f
                    do {
                        val ev = awaitPointerEvent()
                        val fingers = ev.changes.filter { it.pressed }
                        // One finger on a picture that fits belongs to the pager.
                        if (fingers.size > 1 || (scale > 1.01f && fingers.isNotEmpty())) {
                            val pan = ev.calculatePan()
                            moved += abs(pan.x) + abs(pan.y)
                            // A tap wobbles a little: leave it to the tap detector.
                            if (fingers.size > 1 || moved > viewConfiguration.touchSlop) {
                                val c = fingers.fold(Offset.Zero) { a, f -> a + f.position } / fingers.size.toFloat()
                                change(ev.calculateZoom(), c - Offset(size.width / 2f, size.height / 2f), pan)
                                ev.changes.forEach { if (it.positionChanged()) it.consume() }
                            }
                        }
                    } while (ev.changes.any { it.pressed })
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        val zoom = Modifier.graphicsLayer {
            scaleX = scale
            scaleY = scale
            translationX = offset.x
            translationY = offset.y
        }
        val p = picture
        when {
            p is Picture.Ready -> Image(p.bitmap.asImageBitmap(), e.name, Modifier.fillMaxSize().then(zoom), contentScale = ContentScale.Fit)
            thumb != null -> Image(thumb, e.name, Modifier.fillMaxSize().then(zoom), contentScale = ContentScale.Fit)
            else -> Surface(Modifier.size(200.dp), color = MaterialTheme.colorScheme.surfaceVariant, shape = MaterialTheme.shapes.large) {
                Box(contentAlignment = Alignment.Center) { Text(kindText(e), Modifier.widthIn(max = 180.dp), style = MaterialTheme.typography.titleMedium) }
            }
        }
        if (p == Picture.Loading) CircularProgressIndicator()
    }
}
