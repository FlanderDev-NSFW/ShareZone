package dev.sharezone

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.drawable.AdaptiveIconDrawable
import android.graphics.drawable.Drawable
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.io.File

/** The icons as a launcher and the notification bar draw them. Pictures: build/test-screens. */
@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], application = android.app.Application::class)
class IconTest {
    private val context = RuntimeEnvironment.getApplication()

    private fun draw(d: Drawable, size: Int, name: String, behind: Int = 0) = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888).also { b ->
        b.eraseColor(behind)
        d.setBounds(0, 0, size, size)
        d.draw(Canvas(b))
        File("build/test-screens").mkdirs()
        File("build/test-screens/$name.png").outputStream().use { b.compress(Bitmap.CompressFormat.PNG, 90, it) }
    }

    @Test fun theLauncherIcon() {
        assertEquals(R.mipmap.ic_launcher, context.applicationInfo.icon)
        val icon = context.getDrawable(R.mipmap.ic_launcher) as AdaptiveIconDrawable
        assertTrue("for icons in the colors of the wallpaper", icon.monochrome != null)
        val whole = draw(icon, 432, "icon")
        assertEquals("the middle node", Color.WHITE, whole.getPixel(130, 216))
        assertEquals("the background", context.getColor(R.color.launcher_background), whole.getPixel(300, 216))
        // Launchers cut the layer to any shape, but never within 33 of 108 dp around the middle.
        val glyph = draw(icon.foreground, 432, "icon-foreground")
        for (x in 0 until 432) for (y in 0 until 432) {
            if (Color.alpha(glyph.getPixel(x, y)) > 0) assertTrue("$x, $y could be cut off", Math.hypot(x - 215.5, y - 215.5) <= 132)
        }
    }

    @Test fun theNotificationIcon() {
        val b = draw(context.getDrawable(R.drawable.ic_notification)!!, 96, "icon-notification")
        val edge = (0 until 96).flatMap { listOf(b.getPixel(it, 0), b.getPixel(it, 95), b.getPixel(0, it), b.getPixel(95, it)) }
        assertTrue("nothing is cut off", edge.all { Color.alpha(it) == 0 })
        assertEquals("a shape on nothing, not a square", 0, Color.alpha(b.getPixel(70, 48)))
        assertEquals(255, Color.alpha(b.getPixel(28, 48)))
    }
}
