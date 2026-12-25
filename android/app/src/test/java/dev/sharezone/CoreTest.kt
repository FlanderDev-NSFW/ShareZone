package dev.sharezone

import android.app.Application
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.database.MatrixCursor
import android.net.Uri
import android.os.Looper
import android.os.ParcelFileDescriptor
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.Implementation
import org.robolectric.annotation.Implements
import org.robolectric.annotation.RealObject
import org.robolectric.shadows.ShadowEnvironment
import org.robolectric.shadows.ShadowParcelFileDescriptor
import androidx.work.Configuration
import androidx.work.WorkManager
import com.sun.jna.Function
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import uniffi.sharezone_ffi.ArrivedRecord
import uniffi.sharezone_ffi.ConditionsRecord
import uniffi.sharezone_ffi.Phone
import uniffi.sharezone_ffi.Policy
import uniffi.sharezone_ffi.PrefsRecord
import uniffi.sharezone_ffi.Purpose
import uniffi.sharezone_ffi.Role
import uniffi.sharezone_ffi.SeedWrapper
import uniffi.sharezone_ffi.ShareZone
import uniffi.sharezone_ffi.Stage
import uniffi.sharezone_ffi.newPhrase
import uniffi.sharezone_ffi.parseLink
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.net.ServerSocket
import java.net.Socket
import java.nio.file.Files.createTempDirectory
import java.security.Key
import java.security.KeyStoreSpi
import java.security.Provider
import java.security.SecureRandom
import java.security.Security
import java.security.cert.Certificate
import java.security.spec.AlgorithmParameterSpec
import java.util.Collections
import java.util.Date
import javax.crypto.KeyGeneratorSpi
import javax.crypto.SecretKey
import javax.crypto.spec.SecretKeySpec

/** The app after an update from the one with accounts, without its screens. */
class UpdatedApp : Application() {
    override fun onCreate() {
        super.onCreate()
        if (System.getProperty("sz.ffi") == null) return
        System.setProperty("jna.library.path", System.getProperty("sz.ffi")!!)
        ShadowEnvironment.addExternalDir("sdcard")
        Security.addProvider(FakeKeystore())
        WorkManager.initialize(this, Configuration.Builder().build())
        getSharedPreferences(Core.PREFS, Context.MODE_PRIVATE).edit().putString("server", "https://old.example.org").putBoolean("push_ready", true).commit()
        File(filesDir, "state.db").writeText("the old one")
        Notes.channels(this)
        Core.init(this)
    }
}

/** This phone (Anna's) on the real core, and Bob's as Kotlin sees it. See build.gradle.kts for what it needs. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = UpdatedApp::class, shadows = [RealDescriptors::class])
class CoreTest {
    private val app get() = RuntimeEnvironment.getApplication()
    private var server: Process? = null
    private lateinit var url: String
    private val temp = createTempDirectory("sz-test").toFile()

    @Before fun startServer() {
        val program = System.getProperty("sz.server")
        assumeTrue("needs -Psz.ffi and -Psz.server", program != null && System.getProperty("sz.ffi") != null)
        val port = ServerSocket(0).use { it.localPort }
        url = "http://127.0.0.1:$port"
        val b = ProcessBuilder(program).redirectErrorStream(true).redirectOutput(File(temp, "server.log"))
        b.environment() += mapOf("SZ_BIND" to "127.0.0.1:$port")
        server = b.start()
        until("the server") { runCatching { Socket("127.0.0.1", port).close() }.isSuccess }
    }

    @After fun stopServer() {
        server?.destroy()
        temp.deleteRecursively()
    }

    private fun <T> until(what: String, get: () -> T?): T {
        repeat(1000) {
            shadowOf(Looper.getMainLooper()).idle()
            get()?.takeIf { it != false }?.let { return it }
            Thread.sleep(20)
        }
        throw AssertionError("waited too long for: $what")
    }

    private inner class Bob : Phone, SeedWrapper {
        override fun wrap(plain: ByteArray) = plain
        override fun unwrap(wrapped: ByteArray) = wrapped
        override fun openFd(uri: String) = ParcelFileDescriptor.open(File(uri), ParcelFileDescriptor.MODE_READ_ONLY).detachFd()
        override fun keep(file: ArrivedRecord) = File(temp, "bob-${file.name}").also { File(file.path).renameTo(it) }.path
        override fun conditions() = ConditionsRecord(metered = false, lowBattery = false)

        val sz = runBlocking {
            val data = File(temp, "bob").apply { mkdirs() }
            ShareZone.open(data.path, File(temp, "bob-incoming").path, this@Bob, this@Bob)
        }
    }

    @Test fun anUpdateAndEverythingAfterIt() {
        val media = Robolectric.buildContentProvider(FakeMedia::class.java).create("media").get()
        until("opening") { Core.now() }
        assertNull(Core.me.value)
        val old = app.getSharedPreferences(Core.PREFS, Context.MODE_PRIVATE)
        assertFalse(old.contains("server") || old.contains("push_ready"))

        // The first start.
        val vm = AppViewModel(app as Application)
        until("the first start") { vm.screen.value == Screen.Welcome }
        vm.edit(Start(name = "Anna", device = "Anna's phone"))
        vm.begin()
        val phrase = vm.start.value.phrase!!
        assertEquals(12, phrase.split(" ").size)
        vm.begin()
        assertNull("not before they are written down", Core.me.value)
        vm.edit(vm.start.value.copy(written = true))
        vm.begin()
        until("the overview") { vm.screen.value == Screen.Home }
        assertNull("not kept", vm.start.value.phrase)
        vm.onVisible()

        vm.createZone(url, "Family")
        val zone = (until("the zone") { vm.screen.value as? Screen.Zone }).id
        assertEquals("Family", Core.zones.value.single().name)

        // Bob joins with the link that is sent to him.
        val bob = Bob().sz
        bob.introduce("Bob", "Bob's phone", newPhrase())
        runBlocking { bob.wake() }
        vm.invite(zone, Purpose.PERSON, Role.MEMBER)
        val p = until("the link") { Core.pairings.value.singleOrNull() }
        until("being kept running for it") { Core.active.value }
        val j = runBlocking { bob.join(parseLink(shareText(p, "Family"))!!.link, null, null) }
        val s = until("the code") { Core.pairings.value.singleOrNull()?.stage as? Stage.Compare }
        assertEquals("Bob" to "Bob's phone", s.who to s.device)
        assertEquals(s.code, until("Bob's code") { bob.pairings().single().stage as? Stage.Compare }.code)
        vm.confirm(p.id)
        until("Bob being in") { bob.pairings().single { it.id == j }.stage is Stage.Done }
        until("being told so") { vm.message.value == "Bob is in “Family” now." }
        until("nothing left to do") { !Core.active.value && Core.pairings.value.isEmpty() }

        // A file from him, by itself without a question.
        runBlocking { bob.setPrefs(PrefsRecord(Policy.ALWAYS_AUTO, wifiOnly = false, pauseOnLowBattery = false, stripGps = false, relayOnly = false)) }
        val picture = ByteArray(300_000) { (it * 7).toByte() }
        bob.addSharedFile(File(temp, "a.bin").apply { writeBytes(picture) }.path, "harbour.jpg", "image/jpeg", zone, null)
        runBlocking { bob.publish() }
        val f = until("the file") { vm.files.value.singleOrNull() }
        assertEquals("harbour.jpg from Bob (Bob's phone)", "${f.name} from ${f.from}")
        vm.fileActions.download(f)
        val at = until("having it") { vm.files.value.single().sharedUri() }
        assertArrayEquals(picture, media.files[Uri.parse(at)]!!.readBytes())
        assertEquals("${Files.RECEIVED_DIR}/", media.values[Uri.parse(at)]!!.getAsString("relative_path"))

        // One of Anna's; Bob has to wait for her answer, which she gives in the notification.
        vm.onHidden()
        Awake.hold("test")
        Core.now()!!.addSharedFile(File(temp, "b.bin").apply { writeBytes(picture + 1) }.path, "beach.jpg", "image/jpeg", zone, null)
        runBlocking { Core.now()!!.publish() }
        val g = until("her file") { bob.files(zone).singleOrNull { it.name == "beach.jpg" } }
        val got = Core.scope.async { bob.download(zone, g.id) }
        val nm = shadowOf(app.getSystemService(android.app.NotificationManager::class.java))
        val n = until("the question") { nm.getNotification("ask-${Core.transfers.value.firstOrNull()?.id}", 1) }
        assertEquals("Send", n.actions[0].title)
        Robolectric.buildService(TransferService::class.java, shadowOf(n.actions[0].actionIntent).savedIntent).create().startCommand(0, 1)
        runBlocking { got.await() }
        assertArrayEquals(picture + 1, File(temp, "bob-beach.jpg").readBytes())
        until("the question being gone") { nm.allNotifications.none { it.extras.getString("android.title")?.contains("wants a file") == true } }

        // Out of sight, and back.
        fun there() = bob.zones().single().people.single { !it.me }.devices.single().here
        until("being there") { there() }
        Awake.release("test")
        Awake.release("service")
        until("the goodbye") { !there() }
        vm.onVisible()
        until("being back") { there() }

        // Another recovery phrase.
        vm.navigate(Screen.NewPhrase)
        val other = vm.renewal.value!!.phrase!!
        assertNotEquals(phrase, other)
        vm.renewPhrase()
        assertEquals("not before it is written down", Screen.NewPhrase, vm.screen.value)
        vm.setWritten(true)
        vm.renewPhrase()
        until("it being used") { vm.screen.value == Screen.Settings && vm.message.value?.startsWith("Your new recovery phrase works") == true }
        assertNull("not kept", vm.renewal.value)

        // Leaving it all.
        vm.navigate(Screen.Settings)
        vm.startOver(false)
        until("the first start again") { vm.screen.value == Screen.Welcome && vm.over.value == null }
        until("Bob being alone") { bob.zones().single().people.size == 1 }
        assertTrue(Core.zones.value.isEmpty() && Core.now()!!.zones().isEmpty())
        assertEquals("neither read nor deleted", "the old one", File(app.filesDir, "state.db").readText())

        // It begins anew, as another device of Bob's: he tapped the link on it.
        runBlocking { bob.invite(zone, Purpose.DEVICE, Role.MEMBER) }
        vm.arrived(bob.pairings().single { it.zoneId != null }.link)
        assertEquals("only shown", Screen.Welcome to Way.OtherDevice, vm.screen.value to vm.start.value.way)
        assertTrue(Core.pairings.value.isEmpty())
        vm.edit(vm.start.value.copy(device = "Bob's tablet"))
        vm.begin()
        val d = until("the code again") { bob.pairings().firstOrNull { it.stage is Stage.Compare } }
        assertEquals((d.stage as Stage.Compare).code, until("the same") { Core.pairings.value.singleOrNull()?.stage as? Stage.Compare }.code)
        bob.confirmPairing(d.id)
        until("being his") { Core.me.value?.name == "Bob" && vm.screen.value == Screen.Home }
        assertEquals("Family", Core.zones.value.single().name)
        assertEquals(listOf("Bob's phone", "Bob's tablet"), Core.zones.value.single().people.single().devices.map { it.name }.sorted())
        runBlocking { bob.shutDown() }
    }
}

/** Robolectric can't hand over file descriptors to native code. */
@Implements(ParcelFileDescriptor::class)
class RealDescriptors : ShadowParcelFileDescriptor() {
    @RealObject private lateinit var real: ParcelFileDescriptor

    @Implementation
    fun detachFd(): Int = Function.getFunction("c", "dup").invokeInt(arrayOf(real.fd)).also { real.close() }
}

/** MediaStore, as far as the app uses it for downloads. */
class FakeMedia : ContentProvider() {
    val files: MutableMap<Uri, File> = Collections.synchronizedMap(mutableMapOf())
    val values: MutableMap<Uri, ContentValues> = Collections.synchronizedMap(mutableMapOf())

    override fun onCreate() = true
    override fun getType(uri: Uri): String? = null
    override fun query(uri: Uri, p: Array<out String>?, s: String?, a: Array<out String>?, o: String?) = MatrixCursor(p ?: emptyArray())
    override fun insert(uri: Uri, v: ContentValues?): Uri = Uri.withAppendedPath(uri, "${files.size + 1}").also {
        files[it] = File.createTempFile("media", null).apply { deleteOnExit() }
        values[it] = v!!
    }
    override fun update(uri: Uri, v: ContentValues?, s: String?, a: Array<out String>?) = 1
    override fun delete(uri: Uri, s: String?, a: Array<out String>?) = if (files.remove(uri) != null) 1 else 0
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor = ParcelFileDescriptor.open(files[uri], ParcelFileDescriptor.parseMode(mode))
}

/** Stands in for the Android Keystore, which Robolectric doesn't have. */
class FakeKeystore : Provider("AndroidKeyStore", 1.0, "for tests") {
    init {
        put("KeyStore.AndroidKeyStore", Store::class.java.name)
        put("KeyGenerator.AES", Generator::class.java.name)
    }

    companion object {
        var key: SecretKey? = null
    }

    class Generator : KeyGeneratorSpi() {
        override fun engineInit(random: SecureRandom?) {}
        override fun engineInit(params: AlgorithmParameterSpec?, random: SecureRandom?) {}
        override fun engineInit(size: Int, random: SecureRandom?) {}
        override fun engineGenerateKey() = SecretKeySpec(ByteArray(32).also { SecureRandom().nextBytes(it) }, "AES").also { key = it }
    }

    class Store : KeyStoreSpi() {
        override fun engineGetKey(alias: String?, password: CharArray?): Key? = key
        override fun engineLoad(stream: InputStream?, password: CharArray?) {}
        override fun engineGetCertificateChain(alias: String?): Array<Certificate>? = null
        override fun engineGetCertificate(alias: String?): Certificate? = null
        override fun engineGetCreationDate(alias: String?): Date? = null
        override fun engineSetKeyEntry(alias: String?, key: Key?, password: CharArray?, chain: Array<out Certificate>?) {}
        override fun engineSetKeyEntry(alias: String?, key: ByteArray?, chain: Array<out Certificate>?) {}
        override fun engineSetCertificateEntry(alias: String?, cert: Certificate?) {}
        override fun engineDeleteEntry(alias: String?) {}
        override fun engineAliases() = Collections.emptyEnumeration<String>()
        override fun engineContainsAlias(alias: String?) = key != null
        override fun engineSize() = 0
        override fun engineIsKeyEntry(alias: String?) = true
        override fun engineIsCertificateEntry(alias: String?) = false
        override fun engineGetCertificateAlias(cert: Certificate?): String? = null
        override fun engineStore(stream: OutputStream?, password: CharArray?) {}
    }
}
