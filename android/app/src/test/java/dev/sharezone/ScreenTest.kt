package dev.sharezone

import android.graphics.Bitmap
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.isRoot
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onFirst
import org.junit.After
import org.junit.Rule
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import uniffi.sharezone_ffi.DeviceRecord
import uniffi.sharezone_ffi.PersonRecord
import uniffi.sharezone_ffi.PushState
import uniffi.sharezone_ffi.Role
import uniffi.sharezone_ffi.ZoneRecord
import java.io.File

/** Screens drawn for real on the JVM. Pictures: build/test-screens. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], application = android.app.Application::class, qualifiers = "w380dp-h800dp-xhdpi")
abstract class ScreenTest {
    @get:Rule val ui = createAndroidComposeRule<androidx.activity.ComponentActivity>()

    @After fun usualColors() {
        Look.theme.value = Theme.System
    }

    fun shot(name: String) {
        ui.waitForIdle()
        val out = File("build/test-screens").apply { mkdirs() }
        val root = ui.onAllNodes(isRoot()).let { all -> runCatching { ui.onNode(isDialog()).also { it.assertExists() } }.getOrElse { all.onFirst() } }
        File(out, "$name.png").outputStream().use { root.captureToImage().asAndroidBitmap().compress(Bitmap.CompressFormat.PNG, 90, it) }
    }

    /** In light and dark colors. */
    fun shots(name: String) {
        Look.theme.value = Theme.Light
        shot(name)
        Look.theme.value = Theme.Dark
        shot("$name-dark")
        Look.theme.value = Theme.Light
        ui.waitForIdle()
    }

    fun show(content: @Composable () -> Unit) {
        Look.theme.value = Theme.Light
        ui.setContent { ShareZoneTheme { Surface(androidx.compose.ui.Modifier) { content() } } }
    }
}

fun device(name: String, isThis: Boolean = false, here: Boolean = true) = DeviceRecord(id = "d-$name", name = name, isThis = isThis, here = here)

fun person(name: String, role: Role, vararg devices: DeviceRecord, me: Boolean = false, canRemove: Boolean = false, removers: List<String> = emptyList()) =
    PersonRecord(id = "p-$name", name = name, role = role, me = me, canRemove = canRemove, removers = removers, devices = devices.toList())

val anna = person("Anna", Role.OWNER, device("Pixel", isThis = true), device("Laptop", here = false), me = true)
val bob = person("Bob", Role.MEMBER, device("Bob's phone"), canRemove = true)

fun zone(name: String = "Family", people: List<PersonRecord> = listOf(anna, bob), isIn: Boolean = true, leaving: Boolean = false, push: PushState = PushState.FINE, problem: String? = null, lastContact: Long? = 1) = ZoneRecord(
    id = "z-$name", name = name, days = 7u, stripGps = false, people = people, isIn = isIn, leaving = leaving,
    canShare = isIn && people[0].role != Role.VIEWER, owner = isIn && people[0].role == Role.OWNER, lastContact = lastContact, problem = problem, notice = null, phraseMissing = false, publish = true, autoPull = false, push = push,
)
