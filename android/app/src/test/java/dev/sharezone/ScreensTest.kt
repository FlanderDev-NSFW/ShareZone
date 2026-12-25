package dev.sharezone

import android.view.WindowManager
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.robolectric.annotation.Config
import uniffi.sharezone_ffi.MeRecord
import uniffi.sharezone_ffi.PairingRecord
import uniffi.sharezone_ffi.Phase
import uniffi.sharezone_ffi.PhraseQuestion
import uniffi.sharezone_ffi.Policy
import uniffi.sharezone_ffi.PrefsRecord
import uniffi.sharezone_ffi.Purpose
import uniffi.sharezone_ffi.PushState
import uniffi.sharezone_ffi.Role
import uniffi.sharezone_ffi.SendingRecord
import uniffi.sharezone_ffi.Stage
import uniffi.sharezone_ffi.TransferRecord

@Config(qualifiers = "w380dp-h1100dp-xhdpi")
class ScreensTest : ScreenTest() {
    private val calls = mutableListOf<String>()
    private val link = "sharezone:join:" + "eyJ2IjoyLCJzZXJ2ZXIiOiJodHRwczovL3NoYXJlem9uZS5leGFtcGxlLm9yZyJ9".repeat(4)

    private val does = object : Actions {
        override fun begin() { calls += "begin" }
        override fun copyPhrase(words: String) { calls += "copy phrase" }
        override fun answerPhrase(id: String, yes: Boolean) { calls += "phrase $id $yes" }
        override fun invite(zone: String, purpose: Purpose, role: Role) { calls += "invite $purpose $role" }
        override fun shareLink(p: PairingRecord, zoneName: String) { calls += "share $zoneName" }
        override fun confirm(pairing: ULong) { calls += "confirm $pairing" }
        override fun cancel(pairing: ULong) { calls += "cancel $pairing" }
        override fun decide(transfer: ULong, yes: Boolean) { calls += "decide $transfer $yes" }
        override fun createZone(server: String, name: String) { calls += "create $name on $server" }
        override fun setRole(zone: String, member: String, role: Role) { calls += "role $member $role" }
        override fun removePerson(zone: String, member: String, name: String) { calls += "remove $name" }
        override fun removeDevice(zone: String, device: String) { calls += "remove $device" }
        override fun leave(zone: String) { calls += "leave" }
        override fun forget(zone: String) { calls += "forget" }
        override fun setDays(zone: String, days: Int) { calls += "days $days" }
        override fun setPrefs(p: PrefsRecord) { calls += "relay ${p.relayOnly}" }
        override fun askStartOver(ask: Boolean) { calls += "over $ask" }
        override fun startOver(anyway: Boolean) { calls += "start over $anyway" }
        override fun navigate(to: Screen) { calls += "to $to" }
    }

    private fun pairing(purpose: Purpose, stage: Stage, fromHere: Boolean = true, id: ULong = 1uL) =
        PairingRecord(id = id, zoneId = "z-Family".takeIf { fromHere }, purpose = purpose, link = link, until = System.currentTimeMillis() + 86_300_000, who = null, stage = stage)

    private fun question(id: ULong = 5uL) = TransferRecord(id = id, zoneId = "z-Family", fileId = "f", name = "sunset.jpg", who = "Bob (Bob's phone)", phase = Phase.Question, done = 0uL, total = 0uL)

    private fun secure() = ui.activity.window.attributes.flags and WindowManager.LayoutParams.FLAG_SECURE != 0

    @Test fun theFirstStart() {
        var s by mutableStateOf(Start(device = "Pixel 9"))
        val edits = object : Actions by does {
            override fun edit(start: Start) { s = start }
        }
        show { WelcomeScreen(s, false, emptyList(), emptyList(), edits) }
        ui.onNodeWithText("Your name").performTextInput("Anna")
        shots("welcome-new")
        assertFalse(secure())
        ui.onNodeWithText("Continue").performClick()
        ui.onNodeWithText("I use it on another device").performClick()
        ui.onNodeWithText("Your name").assertDoesNotExist()
        shot("welcome-other")
        ui.onNodeWithText("I lost my devices").performClick()
        ui.waitForIdle()
        assertTrue("typing the phrase can't be recorded", secure())
        shots("welcome-lost")

        s = Start(name = "Anna", device = "Pixel 9", phrase = "abandon ability able about above absent absorb abstract absurd abuse access accident")
        ui.waitForIdle()
        assertTrue("the phrase can't be photographed", secure())
        ui.onNodeWithText("Continue").assertIsNotEnabled()
        shots("phrase")
        ui.onNodeWithText("I've written them down").performClick()
        ui.onNodeWithText("Continue").assertIsEnabled().performClick()
        ui.onNodeWithText("Copy").performClick()
        ui.onNodeWithText("Back").performClick()
        ui.waitForIdle()
        assertFalse(secure())
        assertEquals("nothing is kept of it", null to false, s.phrase to s.written)
        assertEquals(listOf("begin", "begin", "copy phrase"), calls)
    }

    @Test fun invitations() {
        var p by mutableStateOf(pairing(Purpose.PERSON, Stage.Waiting))
        show { Page(listOf(p), emptyList(), listOf(zone()), does) {} }
        ui.onNodeWithContentDescription("QR code of the link").assertIsDisplayed()
        ui.onNodeWithText("Works once, for 24 hours", substring = true).assertIsDisplayed()
        shots("invitation")
        ui.onNodeWithText("Send link…").performClick()
        p = pairing(Purpose.PERSON, Stage.Compare("Bob", "Bob's phone", "123456"))
        ui.onNodeWithText("It's the same: let them in").performClick()
        assertEquals("a tap meant for what was there before doesn't count", listOf("share Family"), calls)
        ui.onNodeWithText("123 456").assertIsDisplayed()
        shots("compare")
        Thread.sleep(900)
        ui.onNodeWithText("It's the same: let them in").performClick()
        ui.onNodeWithText("It's different").performClick()
        assertEquals(listOf("share Family", "confirm 1", "cancel 1"), calls)
        p = pairing(Purpose.RECOVER, Stage.Compare("", "New phone", "123456"))
        ui.onNodeWithText("Is this the person you made the link for?").assertIsDisplayed()
        p = pairing(Purpose.DEVICE, Stage.Compare("Anna", "Laptop", "123456"))
        ui.onNodeWithText("It's the same: let it in").assertIsDisplayed()
        p = pairing(Purpose.PERSON, Stage.Failed("The other side didn't answer in time. Try again with a new link."))
        shots("pairing-failed")
    }

    @Test fun anotherRecoveryPhrase() {
        val q = PhraseQuestion("ab", "Laptop", listOf("Family", "Work"))
        val z = zone().copy(notice = "The mailbox is full.", phraseMissing = true)
        show { Page(emptyList(), emptyList(), listOf(z), does, listOf(q)) { home(listOf(z), emptyList(), MediaScanner.Access(true, false, true), 0, "", false, does) {} } }
        ui.onNodeWithText("made on your device “Laptop”, for “Family”, “Work”", substring = true).assertIsDisplayed()
        ui.onNodeWithText("The mailbox is full.", substring = true).assertIsDisplayed()
        ui.onNodeWithText("doesn't bring you back into this zone", substring = true).assertIsDisplayed()
        ui.onNodeWithText("It wasn't me").performClick()
        assertTrue("too soon", calls.isEmpty())
        shots("phrase-question")
        Thread.sleep(900)
        ui.onNodeWithText("It wasn't me").performClick()
        ui.onNodeWithText("It was me").performClick()
        assertEquals(listOf("phrase ab false", "phrase ab true"), calls)
    }

    @Test fun openingALink() {
        var p by mutableStateOf(pairing(Purpose.PERSON, Stage.Waiting, fromHere = false))
        show { Page(listOf(p), listOf(question()), listOf(zone()), does) {} }
        ui.onNodeWithText("Opening the link…").assertIsDisplayed()
        p = pairing(Purpose.PERSON, Stage.Compare("", "", "123456"), fromHere = false)
        ui.onNodeWithText("Waiting for them…").assertIsDisplayed()
        shots("compare-joining")
        ui.onNodeWithText("Send").performClick()
        assertTrue("too soon", calls.isEmpty())
        Thread.sleep(900)
        ui.onNodeWithText("Send").performClick()
        assertEquals(listOf("decide 5 true"), calls)
    }

    @Test fun whatALinkDoesIsSaidFirst() {
        show { Spaced { LinkPage(LinkForm(link, needsWords = true), false, does); LinkAbout(Purpose.PERSON, "https://sharezone.example.org") } }
        ui.onNodeWithText("Only open it if you know who it's from.", substring = true).assertIsDisplayed()
        shots("link")
    }

    @Test fun home() {
        var zones by mutableStateOf(emptyList<uniffi.sharezone_ffi.ZoneRecord>())
        var access by mutableStateOf(MediaScanner.Access(media = false, partial = false, allFiles = false))
        show { Page(emptyList(), emptyList(), zones, does) { home(zones, emptyList(), access, 2, "https://sharezone.example.org", false, does) {} } }
        ui.onNodeWithText("Create").assertIsNotEnabled()
        ui.onNodeWithText("Name").performTextInput("Family")
        ui.onNodeWithText("Create").performClick()
        shots("home-empty")
        access = MediaScanner.Access(media = true, partial = false, allFiles = false)
        zones = listOf(zone(), zone("Old friends", isIn = false), zone("Office", listOf(anna), problem = "x"))
        ui.onNodeWithText("2 people, 1 active now").assertIsDisplayed()
        shots("home")
        ui.onNodeWithText("Office").performClick()
        assertEquals(listOf("create Family on https://sharezone.example.org", "to Zone(id=z-Office)"), calls)
    }

    @Test fun people() {
        val eve = person("Eve", Role.OWNER, device("Eve's tablet", here = false), removers = listOf("Bob", "Carl"))
        show { Page(emptyList(), emptyList(), emptyList(), does) { item { Spaced { PeoplePage(zone(people = listOf(anna, bob, eve)), does) } } } }
        ui.onNodeWithText("Only Bob or Carl can remove them.").assertIsDisplayed()
        shots("people")
        ui.onNodeWithText("Make owner").performClick()
        ui.onNodeWithText("Leave this zone…").performClick()
        ui.onNodeWithText("Leave").performClick()
        assertEquals(listOf("role p-Bob OWNER", "leave"), calls)
    }

    @Test fun removingSomeoneAsksFirst() {
        show { Spaced { PeoplePage(zone(people = listOf(anna.copy(devices = anna.devices.take(1)), bob)), does) } }
        ui.onNodeWithText("Remove…").performClick()
        shots("remove")
        ui.onNodeWithText("Remove").performClick()
        ui.onNodeWithText("Leave this zone…").performClick()
        ui.onNodeWithText("You're the only owner.", substring = true).assertIsDisplayed()
        shots("leave-last-owner")
        ui.onNodeWithText("Cancel").performClick()
        assertEquals(listOf("remove Bob"), calls)
    }

    @Test fun invitingAndZoneSettings() {
        var z by mutableStateOf(zone())
        show { Spaced { InvitePage(z, false, does); ZoneSettingsPage(z, does) } }
        shots("invite-and-settings")
        ui.onNodeWithText("Someone who only looks").performClick()
        ui.onNodeWithText("A device of mine").performClick()
        ui.onNodeWithText("30 days").performClick()
        assertEquals(listOf("invite PERSON VIEWER", "invite DEVICE MEMBER", "days 30"), calls)
        z = zone(people = listOf(bob.copy(me = true), anna.copy(me = false)))
        ui.onNodeWithText("Only owners can invite other people.").assertIsDisplayed()
        ui.onNodeWithText("Files stay listed for 7 days. Owners can change that.").assertIsDisplayed()
        ui.onNodeWithText("Rename").assertDoesNotExist()
    }

    @Test fun settings() {
        var over by mutableStateOf<Over?>(null)
        val prefs = PrefsRecord(Policy.OWN_AUTO, wifiOnly = false, pauseOnLowBattery = true, stripGps = false, relayOnly = false)
        show { Page(emptyList(), emptyList(), emptyList(), does) { item { Spaced { SettingsPage(prefs, "ntfy wakes this phone when someone wants a file.", MeRecord("Anna", "Pixel"), listOf(zone(people = listOf(anna.copy(devices = anna.devices.take(1))))), Theme.Light, over, does) } } } }
        shots("settings")
        ui.onNodeWithText("Remove ShareZone's data from this phone…").performClick()
        over = Over.Sure
        ui.onNodeWithText("It is your only device in Family", substring = true).assertIsDisplayed()
        shots("start-over")
        ui.onNodeWithText("Leave and forget everything").performClick()
        over = Over.Unreachable
        ui.onNodeWithText("Forget everything anyway").performClick()
        assertEquals(listOf("over true", "over false", "start over false", "over false", "start over true"), calls)
    }

    @Test fun health() {
        val s = Health.State(media = true, partialMedia = false, notifications = false, batteryExempt = true, pushApp = null, push = Push.State.NoApp, pushAppExempt = false, allFiles = false, presence = false)
        assertEquals(2, s.problems)
        assertEquals("nothing to wake it for", 0, s.copy(notifications = true, pushApp = "ntfy", push = Push.State.NoZone, pushAppExempt = true).problems)
        show { Spaced { HealthPage(s, {}, does) } }
        shots("health")
    }

    @Test fun aZoneThatIsGone() {
        show { Page(emptyList(), emptyList(), emptyList(), does) { zoneItems(zone(isIn = false), emptyList(), emptyList(), FileActions(), does) {} } }
        ui.onNodeWithText("Invite").assertDoesNotExist()
        shot("zone-gone")
        ui.onNodeWithText("Remove from this list").performClick()
        assertEquals(listOf("forget"), calls)
    }

    @Test fun somethingIsBroken() {
        show { BrokenScreen("storage: the key can't be opened", does) }
        shots("broken")
    }

    // ------------------------------------------------------------ without a screen

    @Test fun textsReadWell() {
        assertEquals("24 hours", leftFor(86_400_000, 1000))
        assertEquals("60 minutes", leftFor(3_600_000, 0))
        assertEquals("only you · you're an owner · files stay listed for 7 days", about(zone(people = listOf(anna))))
        assertEquals("You have left", about(zone(isIn = false, leaving = true)))
        assertEquals("A, B or C", names(listOf("A", "B", "C")))
        assertEquals("This phone leaves all zones and forgets everything about them. Your other devices stay in.", overText(listOf(zone())))
        assertEquals(null, status(listOf(zone(isIn = false))) { "" })
        assertEquals(true to "Connecting…", status(listOf(zone(lastContact = null))) { "" })
        assertEquals("The server for “B” can't be reached, last reached an hour ago. What you share meanwhile is told later.", status(listOf(zone("A"), zone("B", problem = "x"))) { "an hour ago" }?.second)
        assertTrue(shareText(pairing(Purpose.PERSON, Stage.Waiting), "Family").startsWith("Join my zone “Family” in ShareZone: install the app and open this link in it:\nsharezone:join:"))
        assertEquals("one's own device needs no explanation", link, shareText(pairing(Purpose.DEVICE, Stage.Waiting), "Family"))
    }

    @Test fun notificationsForQuestionsAndCodes() {
        val open = Notes.open(
            listOf(question(), question(6uL).copy(phase = Phase.Moving)),
            listOf(pairing(Purpose.PERSON, Stage.Compare("Bob", "Bob's phone", "123456"), id = 2uL), pairing(Purpose.PERSON, Stage.Compare("", "", "123456"), fromHere = false, id = 3uL), pairing(Purpose.DEVICE, Stage.Waiting, id = 4uL)),
        ) { "Family" }
        assertEquals(mapOf("ask-5" to ("Bob (Bob's phone) wants a file" to "sunset.jpg"), "code-2" to ("Bob opened your link" to "Open ShareZone to compare the code and let them into “Family”.")), open)
        assertTrue("the code itself is for the app", open.values.none { "123" in it.second })
    }

    @Test fun whatTheServiceSays() {
        val sending = listOf(SendingRecord("a.jpg", "Bob (Bob's phone)", 50uL, 200uL))
        assertEquals(Triple("Sending a.jpg to Bob (Bob's phone) (+1)", 25, false), TransferService.describe(listOf(question().copy(phase = Phase.Asking)), sending, emptyList()))
        assertEquals(Triple("Receiving sunset.jpg from Bob (Bob's phone)", null, false), TransferService.describe(listOf(question().copy(phase = Phase.Asking)), emptyList(), emptyList()))
        assertEquals(Triple("Waiting for someone to open your link", null, true), TransferService.describe(emptyList(), emptyList(), listOf(pairing(Purpose.PERSON, Stage.Waiting))))
        assertEquals("Opening a link…", TransferService.describe(emptyList(), emptyList(), listOf(pairing(Purpose.PERSON, Stage.Waiting, fromHere = false))).first)
        assertEquals("Connected…", TransferService.describe(emptyList(), emptyList(), emptyList()).first)
    }

    @Test fun anAddressForEachZone() {
        val zones = listOf(zone("new", push = PushState.NONE), zone("fine"), zone("outdated", push = PushState.OUTDATED), zone("gone", isIn = false))
        val registered = setOf("z-fine", "z-outdated", "z-gone", "z-forgotten")
        assertEquals(setOf("z-gone", "z-forgotten", "z-outdated") to setOf("z-new", "z-fine", "z-outdated"), Push.plan(zones, registered) { false })
        // Asked for a moment ago: not again, and what is outdated isn't given up once more.
        assertEquals(setOf("z-gone", "z-forgotten") to emptySet<String>(), Push.plan(zones, registered) { true })
    }

    @Test fun placesToGoBackTo() {
        assertEquals(Screen.Zone("z"), Screen.People("z").back)
        assertEquals(Screen.Settings, Screen.Health.back)
        assertNull(Screen.Home.back)
        assertNull(Screen.Welcome.back)
    }
}
