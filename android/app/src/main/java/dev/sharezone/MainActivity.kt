package dev.sharezone

import android.Manifest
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
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.compose.runtime.getValue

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
        Work.armAll(this)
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
            val dark = isSystemInDarkTheme()
            MaterialTheme(colorScheme = if (dark) darkColorScheme() else lightColorScheme()) {
                val screen by vm.screen.collectAsStateWithLifecycle()
                BackHandler(enabled = screen is Screen.Zone || screen == Screen.Devices || screen == Screen.Health) { vm.back() }
                AppUi(vm, onRequestAccess = ::requestMediaAccess)
            }
        }
        vm.start()
        UpdateWork.arm(this)
    }

    override fun onResume() {
        super.onResume()
        contentResolver.registerContentObserver(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, true, observer)
        contentResolver.registerContentObserver(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, true, observer)
        val access = MediaScanner.access(this)
        // All files access was just granted or withdrawn: watch MediaStore.Files too, or stop.
        if (access.allFiles != vm.access.value.allFiles) Work.armIndex(this, androidx.work.ExistingWorkPolicy.REPLACE)
        vm.access.value = access
        if (vm.screen.value == Screen.Connecting) {
            vm.start()
        } else if (vm.screen.value != Screen.Setup && vm.screen.value != Screen.Pending) {
            vm.refresh()
            vm.onVisible()
        }
    }

    override fun onPause() {
        vm.onHidden()
        contentResolver.unregisterContentObserver(observer)
        handler.removeCallbacks(refreshSoon)
        super.onPause()
    }
}
