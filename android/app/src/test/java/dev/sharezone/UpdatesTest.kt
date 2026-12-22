package dev.sharezone

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class UpdatesTest {
    @Test
    fun versionsCompareAsNumbers() {
        assertTrue(Updates.isNewer("0.10.0", "0.9.9"))
        assertTrue(Updates.isNewer("0.5.1", "0.5.0"))
        assertFalse(Updates.isNewer("0.5.0", "0.5.0"))
        assertFalse(Updates.isNewer("0.4.2", "0.5.0"))
        assertTrue(Updates.isNewer("1.0", "0.99.99"))
    }

    @Test
    fun checksumsParseBothFormats() {
        val hex = "a".repeat(64)
        val sums = Updates.parseSums("$hex  ShareZone-0.5.0.apk\n$hex  *other.tar.gz\nnot a line\n")
        assertEquals(2, sums.size)
        assertEquals(hex, sums["ShareZone-0.5.0.apk"])
        assertEquals(hex, sums["other.tar.gz"])
    }

    @Test
    fun sha256MatchesTheKnownValue() {
        // SHA-256 of "abc"
        assertEquals("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", Updates.sha256("abc".toByteArray()))
    }
}
