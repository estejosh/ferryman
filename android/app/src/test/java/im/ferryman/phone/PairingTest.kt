package im.ferryman.phone

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Base64

/**
 * Step 10 of the shared relay: a v2 code carries the computer, the relay and the owner.
 * Josh's phone is paired on v1, so v1 has to keep pairing and keep working untouched.
 */
class PairingTest {
    private fun v2(fields: Map<String, String>): String {
        val o = JSONObject()
        for ((k, v) in fields) o.put(k, v)
        return "ferry2:" + Base64.getUrlEncoder().withoutPadding().encodeToString(o.toString().toByteArray())
    }

    private val full = mapOf(
        "name" to "josh", "id" to "dev9", "unlock" to "u-secret", "notify" to "n-secret",
        "computer" to "https://beastly.tailbdd0ba.ts.net:8443",
        "relay" to "https://relay.ferryman.im",
        "owner" to "josh",
    )

    @Test fun aV1CodeStillPairs() {
        val c = Pairing.parse("ferry1:josh:dev9:u-secret:n-secret")!!
        assertEquals(1, c.version)
        assertEquals("josh", c.name)
        assertEquals("dev9", c.id)
        assertEquals("u-secret", c.unlock)
        assertEquals("n-secret", c.notify)
        // v1 says nothing about where anything is.
        assertEquals("", c.computer)
        assertEquals("", c.relay)
        assertEquals("", c.owner)
    }

    @Test fun aV2CodeCarriesComputerRelayAndOwner() {
        val c = Pairing.parse(v2(full))!!
        assertEquals(2, c.version)
        assertEquals("josh", c.name)
        assertEquals("dev9", c.id)
        assertEquals("u-secret", c.unlock)
        assertEquals("n-secret", c.notify)
        assertEquals("https://beastly.tailbdd0ba.ts.net:8443", c.computer)
        assertEquals("https://relay.ferryman.im", c.relay)
        assertEquals("josh", c.owner)
    }

    @Test fun aCodeTheAppCannotReadIsNotACode() {
        assertNull(Pairing.parse(null))
        assertNull(Pairing.parse(""))
        assertNull(Pairing.parse("ferry1:josh:dev9:u-secret"))          // cut off
        assertNull(Pairing.parse("ferry1:josh:dev9::n-secret"))         // empty field
        assertNull(Pairing.parse("ferry3:josh:dev9:u:n"))               // from a newer Ferry
        assertNull(Pairing.parse("ferry2:not-base64-$%"))
        assertNull(Pairing.parse(v2(full - "unlock")))
    }

    /** An address with no scheme is completed to https; one that is not an address is dropped. */
    @Test fun noUrlIsEverBuiltWithoutAScheme() {
        assertEquals("https://relay.example.im", Pairing.parse(v2(full + ("relay" to "relay.example.im")))!!.relay)
        assertEquals("", Pairing.parse(v2(full + ("relay" to "/v1/asks")))!!.relay)
        assertEquals("", Pairing.parse(v2(full + ("computer" to "beastly")))!!.computer)
        // Whatever the code said, the relay actually called always has a scheme.
        for (saved in listOf(null, "", "   ", "/v1/asks", "not an address")) {
            assertTrue(saved.toString(), Pairing.relayOf(saved).startsWith("https://"))
            assertTrue(saved.toString(), Address.usable(Pairing.relayOf(saved) + "/v1/asks"))
        }
        assertEquals(Pairing.OFFICIAL_RELAY, Pairing.relayOf(null))
        assertEquals("https://relay.example.im", Pairing.relayOf("https://relay.example.im/"))
    }

    /** A phone paired before v2 has no relay and no owner saved: it keeps what it had. */
    @Test fun anOldPairingKeepsTheOfficialRelayAndThePlainRoutes() {
        assertEquals(Pairing.OFFICIAL_RELAY, Pairing.relayOf(null))
        assertEquals("/v1", Pairing.ownerPrefix(null))
        assertEquals("/v1", Pairing.ownerPrefix(""))
        assertEquals("https://relay.ferryman.im/v1/asks", Pairing.relayOf(null) + Pairing.ownerPrefix(null) + "/asks")
    }

    @Test fun aPairingThatKnowsItsOwnerUsesTheOwnerRoutes() {
        assertEquals("/v1/o/josh", Pairing.ownerPrefix("josh"))
        assertEquals("https://relay.ferryman.im/v1/o/josh/asks",
            Pairing.relayOf(null) + Pairing.ownerPrefix("josh") + "/asks")
        // An owner id that would escape its path segment counts as no owner at all.
        for (bad in listOf("../root", "a/b", "josh?x", "..", " ", "x".repeat(65))) {
            assertEquals(bad, "/v1", Pairing.ownerPrefix(bad))
        }
        assertEquals("", Pairing.parse(v2(full + ("owner" to "../root")))!!.owner)
    }
}
