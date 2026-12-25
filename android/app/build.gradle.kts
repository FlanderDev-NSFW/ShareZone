import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

// Release signing lives outside the repo: a properties file with storeFile, storePassword,
// keyAlias and keyPassword. Default ~/.android-keys/sharezone-release.properties; override with
// -Psz.signing=<path>. Without it, release builds come out unsigned.
val signingProps = Properties().apply {
    val path = (findProperty("sz.signing") as String?) ?: "${System.getProperty("user.home")}/.android-keys/sharezone-release.properties"
    file(path).takeIf { it.isFile }?.inputStream()?.use { load(it) }
}

android {
    namespace = "dev.sharezone"
    compileSdk = 37
    compileSdkMinor = 1
    defaultConfig {
        applicationId = "dev.sharezone"
        minSdk = 29
        targetSdk = 36
        versionCode = 8
        versionName = "0.6.1"
        ndk { abiFilters += listOf("arm64-v8a") }
        buildConfigField("String", "DEFAULT_SERVER", "\"https://sharezone.flander.dev\"")
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    signingConfigs {
        if (signingProps.isNotEmpty()) create("release") {
            storeFile = file(signingProps.getProperty("storeFile"))
            storePassword = signingProps.getProperty("storePassword")
            keyAlias = signingProps.getProperty("keyAlias")
            keyPassword = signingProps.getProperty("keyPassword")
        }
    }
    buildTypes {
        debug {
            isMinifyEnabled = false
            // Installs next to the release app, so testing never touches its data.
            applicationIdSuffix = ".debug"
            versionNameSuffix = "-debug"
        }
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfigs.findByName("release")?.let { signingConfig = it }
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    testOptions.unitTests.isIncludeAndroidResources = true
    // CoreTest runs the app on the real Rust core. It needs the core built for this computer
    // (-Psz.ffi=<folder of libsharezone_ffi.so>) and a server to start (-Psz.server=<program>).
    testOptions.unitTests.all { t ->
        listOf("sz.ffi", "sz.server").forEach { k -> findProperty(k)?.let { t.systemProperty(k, it) } }
        // The JNA of the app has no native part for computers, but Gradle's own has.
        val jna = gradle.gradleHomeDir?.resolve("lib/plugins")?.listFiles { f -> f.name.matches(Regex("jna-5[.0-9]*jar")) }.orEmpty()
        if (hasProperty("sz.ffi")) t.doFirst { t.classpath = files(*jna) + t.classpath }
    }
    packaging {
        // cargo-ndk output only; nothing else ships native code.
        jniLibs.useLegacyPackaging = false
    }
}

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2026.12.00")
    implementation(composeBom)
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    debugImplementation("androidx.compose.ui:ui-tooling")
    implementation("androidx.activity:activity-compose:1.13.0")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.11.1")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.11.1")
    implementation("androidx.core:core-ktx:1.19.1")
    implementation("androidx.work:work-runtime-ktx:2.12.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    // UniFFI's Kotlin bindings call into libsharezone_ffi.so through JNA.
    implementation("net.java.dev.jna:jna:5.19.1@aar")
    // UnifiedPush: wake-ups through the self-hosted ntfy (DESIGN.md §2, §7.2).
    implementation("org.unifiedpush.android:connector:3.3.6")
    // QR codes for device linking (show and scan).
    implementation("com.journeyapps:zxing-android-embedded:4.3.0")

    testImplementation("junit:junit:4.13.2")
    // Compose screens on the JVM, drawn for real (FilesTest).
    testImplementation(composeBom)
    testImplementation("androidx.compose.ui:ui-test-junit4")
    testImplementation("org.robolectric:robolectric:4.18.1")
    debugImplementation("androidx.compose.ui:ui-test-manifest")
}
