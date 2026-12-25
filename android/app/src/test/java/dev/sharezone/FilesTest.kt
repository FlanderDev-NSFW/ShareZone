package dev.sharezone

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import androidx.compose.material3.Surface
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.doubleClick
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import androidx.compose.ui.test.swipeLeft
import androidx.compose.ui.test.swipeRight
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.robolectric.annotation.Config
import uniffi.sharezone_ffi.FileRecord
import uniffi.sharezone_ffi.Phase
import uniffi.sharezone_ffi.TransferRecord
import java.io.ByteArrayOutputStream
import java.io.File

/** The file list and the gallery. */
class FilesTest : ScreenTest() {
    private fun picture(w: Int, h: Int, color: Int) = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888).also {
        Canvas(it).run {
            drawColor(color)
            drawCircle(w / 2f, h / 2f, h / 3f, Paint().apply { this.color = 0xffffd54f.toInt() })
        }
    }

    private fun bytes(b: Bitmap) = ByteArrayOutputStream().also { b.compress(Bitmap.CompressFormat.PNG, 90, it) }.toByteArray()

    private fun file(id: String, name: String, kind: String, mime: String, mine: Boolean = false, thumb: ByteArray? = null, local: String? = null) = FileRecord(
        id = id, zoneId = "z", mine = mine, from = if (mine) "this device" else "Bob (Bob's phone)", here = mine, name = name, size = 2_345_678uL, mime = mime, kind = kind,
        takenAt = 1_700_000_000_000, thumb = thumb, sharedAt = System.currentTimeMillis() - 600_000, expiresAt = System.currentTimeMillis() + 5 * 86_400_000L, local = local,
    )

    private lateinit var entries: List<FileRecord>

    @Before fun pictures() {
        val file = File.createTempFile("sz-test", ".png").apply { writeBytes(bytes(picture(1600, 1200, 0xff1565c0.toInt()))); deleteOnExit() }
        entries = listOf(
            file("a", "sz-test-harbour-at-dusk-with-a-long-name.jpg", "photo", "image/jpeg", thumb = bytes(picture(256, 192, 0xff2e7d32.toInt()))),
            file("b", "sz-test-mine.png", "screenshot", "image/png", mine = true, thumb = bytes(picture(256, 192, 0xff1565c0.toInt())), local = file.path),
            file("c", "sz-test-report.pdf", "download", "application/pdf", local = "content://downloads/1"),
        )
    }

    private fun transfer(phase: Phase, done: ULong = 0uL) = TransferRecord(id = 1uL, zoneId = "z", fileId = "a", name = "x", who = "Bob", phase = phase, done = done, total = 100uL)

    @Test fun aRowOffersWhatFits() {
        val calls = mutableListOf<String>()
        var viewed: String? = null
        var t by mutableStateOf<TransferRecord?>(null)
        val actions = FileActions(download = { calls += "get ${it.id}" }, stop = { calls += "stop ${it.id}" }, open = { calls += "open ${it.id}" })
        show { Page(emptyList(), emptyList(), emptyList(), object : Actions {}) { zoneItems(zone(), entries, listOfNotNull(t), actions, object : Actions {}) { viewed = it } } }
        shots("list")
        ui.onNodeWithContentDescription("Download ${entries[0].name}").performClick()
        ui.onNodeWithContentDescription("Open ${entries[2].name}").performClick()
        ui.onNodeWithText("sz-test-mine.png").performClick()
        assertEquals("b", viewed)
        t = transfer(Phase.Moving, 40uL)
        ui.onNodeWithContentDescription("Stop downloading ${entries[0].name}").performClick()
        shot("list-receiving")
        t = transfer(Phase.Failed("the other device doesn't wake up"))
        ui.onNodeWithText("Download failed").assertIsDisplayed()
        assertEquals(listOf("get a", "open c", "stop 1"), calls)
    }

    @Test fun theGallerySwipesZoomsAndCloses() {
        var current: String? = "a"
        ui.setContent { Gallery(entries, emptyList(), "a", FileActions(), onTurn = { current = it }, onClose = { current = null }) }
        ui.onNodeWithText("1 of 3").assertIsDisplayed()
        ui.onNodeWithText("Download (2.3 MB)").assertIsDisplayed()
        shot("gallery-preview")
        ui.onRoot().performTouchInput { swipeLeft() }
        ui.waitForIdle()
        assertEquals("b", current)
        ui.waitUntil(10_000) { runCatching { ui.onNodeWithText("2 of 3").assertIsDisplayed() }.isSuccess }
        Thread.sleep(1000) // decoding runs on another thread
        ui.waitForIdle()
        shot("gallery-full")
        // Zoomed in, a swipe moves the picture instead of turning the page, and pulling down doesn't close.
        ui.onRoot().performTouchInput { doubleClick() }
        ui.waitForIdle()
        shot("gallery-zoomed")
        ui.onRoot().performTouchInput { swipeLeft() }
        ui.onRoot().performTouchInput { swipeDown() }
        ui.waitForIdle()
        assertEquals("b", current)
        ui.onRoot().performTouchInput { doubleClick() }
        ui.waitForIdle()
        ui.onRoot().performTouchInput { swipeLeft() }
        ui.waitForIdle()
        assertEquals("c", current)
        shot("gallery-file")
        ui.onRoot().performTouchInput { swipeRight() }
        ui.waitForIdle()
        assertEquals("b", current)
        ui.onNodeWithContentDescription("Details").performClick()
        ui.waitForIdle()
        ui.onNodeWithText("Screenshot · image/png").assertExists()
        ui.activityRule.scenario.onActivity { it.onBackPressedDispatcher.onBackPressed() }
    }

    @Test fun pullingDownClosesTheGallery() {
        var open = true
        ui.setContent { Gallery(entries, emptyList(), "b", FileActions(), onTurn = {}, onClose = { open = false }) }
        ui.onRoot().performTouchInput { swipeDown() }
        ui.waitForIdle()
        assertTrue(!open)
    }

    @Test fun anEntryThatDisappearsDoesntBreakTheGallery() {
        var list by mutableStateOf(entries)
        var closed = false
        ui.setContent { Gallery(list, emptyList(), "c", FileActions(), onTurn = {}, onClose = { closed = true }) }
        ui.onNodeWithText("3 of 3").assertIsDisplayed()
        list = entries.take(2)
        ui.waitForIdle()
        ui.onNodeWithText("2 of 2").assertIsDisplayed()
        list = emptyList()
        ui.waitForIdle()
        assertTrue(closed)
    }

    @Test fun textsReadWell() {
        val now = 1_000_000_000_000
        assertEquals("expires within the hour", leftText(now + 60_000, now))
        assertEquals("expires in 47 h", leftText(now + 47 * 3_600_000L, now))
        assertEquals("expires in 6 days", leftText(now + 6 * 86_400_000L + 5, now))
        assertEquals("PDF file", kindText(entries[2]))
        assertNull("a path in the app's storage can't be opened by other apps", entries[1].sharedUri())
    }

    @Test fun theThemeCanBeForced() {
        ui.setContent { ShareZoneTheme { Surface { ThemeCard(Look.theme.value) { Look.set(ui.activity, it) } } } }
        ui.onNodeWithText("Dark").performClick()
        ui.waitForIdle()
        shot("theme-dark")
        assertEquals(Theme.Dark, Look.theme.value)
        Look.theme.value = Theme.System
        Look.init(ui.activity)
        assertEquals("kept for the next start", Theme.Dark, Look.theme.value)
        Look.set(ui.activity, Theme.System)
    }
}
