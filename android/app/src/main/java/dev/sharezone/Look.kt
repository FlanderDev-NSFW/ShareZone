package dev.sharezone

import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.core.view.WindowCompat
import kotlinx.coroutines.flow.MutableStateFlow

enum class Theme(val label: String) { System("System"), Light("Light"), Dark("Dark") }

/** Light or dark. Kept apart from the account's settings: signing out doesn't change it. */
object Look {
    private const val PREFS = "look"
    val theme = MutableStateFlow(Theme.System)

    fun init(ctx: Context) {
        val saved = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString("theme", null)
        theme.value = Theme.entries.firstOrNull { it.name == saved } ?: Theme.System
    }

    fun set(ctx: Context, t: Theme) {
        ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putString("theme", t.name).apply()
        theme.value = t
    }
}

tailrec fun Context.activity(): Activity? = when (this) {
    is Activity -> this
    is ContextWrapper -> baseContext.activity()
    else -> null
}

@Composable
fun ShareZoneTheme(content: @Composable () -> Unit) {
    val chosen by Look.theme.collectAsState()
    val dark = when (chosen) {
        Theme.System -> isSystemInDarkTheme()
        Theme.Light -> false
        Theme.Dark -> true
    }
    SystemBarIcons(light = dark)
    MaterialTheme(colorScheme = if (dark) darkColorScheme() else lightColorScheme(), content = content)
}

/** The app draws behind the system bars, so their icons have to stand out from its colors. */
@Composable
fun SystemBarIcons(light: Boolean) {
    val view = LocalView.current
    val window = LocalContext.current.activity()?.window ?: return
    SideEffect {
        WindowCompat.getInsetsController(window, view).run {
            isAppearanceLightStatusBars = !light
            isAppearanceLightNavigationBars = !light
        }
    }
}
