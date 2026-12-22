package dev.sharezone

import android.app.Activity
import android.os.Bundle
import java.io.File

/// Opened from the update notification: hands the verified APK to the system installer.
class UpdateInstallActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val path = intent.getStringExtra("apk")
        val apk = path?.let { File(it) }
        if (apk != null && apk.isFile && apk.parentFile == UpdateWork.updatesDir(this)) {
            Updates.install(this, apk)
        }
        finish()
    }
}
