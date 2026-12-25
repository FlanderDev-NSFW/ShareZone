package dev.sharezone

import android.Manifest
import android.content.Intent
import android.database.ContentObserver
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import androidx.compose.runtime.getValue
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {
    private val vm: AppViewModel by viewModels()
    private val handler = Handler(Looper.getMainLooper())
    private val refreshSoon = Runnable { vm.refresh() }

    /** Live updates while the app is visible (DESIGN.md §7.2, ContentObserver). */
    private val observer = object : ContentObserver(handler) {
        override fun onChange(selfChange: Boolean) {
            handler.removeCallbacks(refreshSoon)
            handler.postDelayed(refreshSoon, 2000)
        }
    }

    private val askPermissions = registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
        vm.access.value = MediaScanner.access(this)
        if (Core.me.value != null) Work.armAll(this)
        vm.refresh()
    }

    fun requestMediaAccess() {
        val perms = if (Build.VERSION.SDK_INT >= 33) {
            arrayOf(Manifest.permission.READ_MEDIA_IMAGES, Manifest.permission.READ_MEDIA_VIDEO, Manifest.permission.POST_NOTIFICATIONS)
        } else {
            arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE)
        }
        askPermissions.launch(perms)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent {
            ShareZoneTheme {
                val screen by vm.screen.collectAsStateWithLifecycle()
                BackHandler(enabled = screen.back != null) { vm.back() }
                AppUi(vm, onRequestAccess = ::requestMediaAccess)
            }
        }
        if (savedInstanceState == null) linkIn(intent)
        UpdateWork.arm(this)
        lifecycleScope.launch {
            // Also once the first start is done, or its data is open.
            repeatOnLifecycle(Lifecycle.State.RESUMED) {
                try {
                    Core.me.map { it != null }.distinctUntilChanged().collect { if (it) vm.onVisible() }
                } finally {
                    vm.onHidden()
                }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        linkIn(intent)
    }

    /** A tapped `sharezone:` link; not again when the app is opened from the recent apps. */
    private fun linkIn(i: Intent) {
        if (i.action != Intent.ACTION_VIEW || i.scheme != "sharezone" || i.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
        i.dataString?.let(vm::arrived)
    }

    override fun onResume() {
        super.onResume()
        contentResolver.registerContentObserver(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, true, observer)
        contentResolver.registerContentObserver(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, true, observer)
        val access = MediaScanner.access(this)
        // All files access was just granted or withdrawn: watch MediaStore.Files too, or stop.
        if (access.allFiles != vm.access.value.allFiles) Work.armIndex(this, androidx.work.ExistingWorkPolicy.REPLACE)
        vm.access.value = access
    }

    override fun onPause() {
        contentResolver.unregisterContentObserver(observer)
        handler.removeCallbacks(refreshSoon)
        super.onPause()
    }
}
