package im.ferryman.phone

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test

/** 8 Dec: a blank saved address made every call a relative URL and the app said "can't reach". */
class AddressTest {
    @Test fun aBlankSavedAddressIsNoAddress() {
        assertNull(Address.normalize(""))
        assertNull(Address.normalize("   "))
        assertNull(Address.normalize(null))
    }

    @Test fun aRelativeUrlIsRefused() {
        assertNull(Address.normalize("/api/auth/device/login"))
        assertFalse(Address.usable("/api/auth/device/login"))
        assertFalse(Address.usable("" + "/api/auth/device/login"))
    }

    @Test fun anAddressWithoutAPortIsKeptAsIs() {
        assertEquals("https://beastly.tailbdd0ba.ts.net", Address.normalize("https://beastly.tailbdd0ba.ts.net/"))
        assertTrue(Address.usable("https://beastly.tailbdd0ba.ts.net/api/auth/device/login"))
    }

    @Test fun anAddressIsTidiedOrRefused() {
        assertEquals("https://beastly.tailbdd0ba.ts.net:8443", Address.normalize(" beastly.tailbdd0ba.ts.net:8443/ "))
        assertEquals("http://10.0.2.2:8799", Address.normalize("http://10.0.2.2:8799"))
        assertNull("plain http only for the emulator", Address.normalize("http://beastly.tailbdd0ba.ts.net"))
        assertNull("no path", Address.normalize("https://beastly.tailbdd0ba.ts.net:8443/phone"))
        assertNull("no password in it", Address.normalize("https://josh:pw@beastly.tailbdd0ba.ts.net"))
        assertNull(Address.normalize("https://"))
        assertNull(Address.normalize("not an address at all"))
        assertFalse(Address.usable("ftp://beastly.tailbdd0ba.ts.net/x"))
    }

    @Test fun fallbacksComeAfterTheSavedAddressWithoutRepeats() {
        assertEquals(Address.FALLBACKS, Address.candidates(""))
        assertEquals(Address.FALLBACKS, Address.candidates("https://beastly.tailbdd0ba.ts.net:8443"))
        assertEquals(listOf("https://other.example") + Address.FALLBACKS, Address.candidates("https://other.example/"))
        // The first that answers wins; none answering is null, not a blank address.
        assertEquals(Address.FALLBACKS[1], Address.find("") { it == Address.FALLBACKS[1] || it == Address.FALLBACKS[2] })
        assertNull(Address.find("") { false })
    }

    @Test fun aCallWithoutAnAddressSaysSoPlainly() {
        val e = runCatching { Api.login("", "josh", "id", "unlock") }.exceptionOrNull()
        assertTrue("$e", e is Api.NoAddress)
        assertEquals(Address.MISSING, e!!.message)
    }

    @Test fun aNameThatDoesNotResolveIsTriedOnceMore() {
        val start = System.currentTimeMillis()
        val e = runCatching { Api.login("https://ferry-missing.invalid", "josh", "id", "unlock") }.exceptionOrNull()
        assertTrue("$e", e is java.net.UnknownHostException)
        assertTrue("retried after a pause", System.currentTimeMillis() - start >= 1_000)
    }

    @Test fun aComputerThatAnswersNoIsNotCalledUnreachable() {
        assertEquals("Only Josh can do that.", Why.of(Api.Refused(403, "Only Josh can do that.")))
        assertEquals(Address.MISSING, Why.of(Api.NoAddress()))
        assertTrue(Why.of(java.io.IOException("x")).startsWith("Can't reach"))
    }

    /**
     * The real path, against the live computer: run with FERRY_LIVE=1 on a machine on the
     * tailnet. A blank address finds beastly, and the login reaches it and is turned away
     * (made-up credentials), not lost as a relative URL.
     */
    @Test fun liveABlankAddressFindsTheComputerAndTheLoginReachesIt() {
        assumeTrue(System.getenv("FERRY_LIVE") == "1")
        val base = Address.find("") { Api.answers(it) }
        assertEquals(Address.FALLBACKS[0], base)
        val e = runCatching { Api.login(base!!, "nobody-test", "0", "wrong") }.exceptionOrNull()
        assertTrue("got $e", e is Api.SignedOut || (e is Api.Refused && e.code in 400..499))
        assertTrue(Api.lastAddress.endsWith(":8443"))
    }
}
