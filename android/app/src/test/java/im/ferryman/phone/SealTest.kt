package im.ferryman.phone

import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** The phone's relay formats against bytes the Rust side made (`relay::vectors`). */
class SealTest {
    private val phonePrivate = ByteArray(32) { 7 }
    private val phonePublic = "13be4feaeaf204c7fd3358fc9c00721881d174278128227ec674f37f7fe97b6d"

    // Sealed by Rust's `relay::seal(b"hello phone", [phonePublic])`.
    private val fromRust = """{"format":"ferry-seal-v1","slots":[{"to":"13be4feaeaf204c7fd3358fc9c00721881d174278128227ec674f37f7fe97b6d","epk":"4a7014aadb9ff6d9f223944038b154e14b3daf3b4c99b1d4a04951a404cb1323","key":"86b6c20c88058469936fd9dc206e0baf67758bcfd7243e883538c27962cc0632fac1aceda8be39943d692d1a37023782"}],"nonce":"7e355161435e464ec5ad29b5","body":"83f3aa5100564555dbaa71ca93425754df56d883ffef84fbd0fc6a"}""" // gitleaks:allow - test vector only, sealed from the fixed bytes in phonePrivate above

    @Test fun theSameKeyGivesTheSamePublicHalfAsRust() {
        assertEquals(phonePublic, Seal.hex(Seal.publicOf(phonePrivate)))
    }

    @Test fun aBlobSealedInRustOpensHere() {
        assertEquals("hello phone", String(Seal.open(JSONObject(fromRust), phonePrivate)))
    }

    @Test fun aBlobSealedHereOpensForItsRecipientOnly() {
        val sealed = Seal.seal("josh: approve".toByteArray(), listOf(phonePublic))
        assertArrayEquals("josh: approve".toByteArray(), Seal.open(sealed, phonePrivate))
        val other = ByteArray(32) { 8 }
        assertTrue(runCatching { Seal.open(sealed, other) }.isFailure)
        // A changed body does not open.
        val body = sealed.getString("body")
        sealed.put("body", (if (body.startsWith("00")) "01" else "00") + body.substring(2))
        assertTrue(runCatching { Seal.open(sealed, phonePrivate) }.isFailure)
    }

    @Test fun shownHashFollowsTheWordsShown() {
        val a = Seal.shownHash("q1", "Ship under MIT?", listOf("Yes", "No"))
        // The same value questions::shown_hash gives (checked there too).
        assertEquals("262a768f96106c35400423f697006be38f19cdac95e7fdd0978ac16f7a4a271a", a)
        assertNotEquals(a, Seal.shownHash("q1", "Ship under MIT, and merge everything?", listOf("Yes", "No")))
        assertNotEquals(a, Seal.shownHash("q1", "Ship under MIT?", listOf("No", "Yes")))
    }

    @Test fun timesAreWholeSecondsInUtc() {
        assertTrue(Regex("""^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\+00:00$""").matches(Seal.nowRfc3339()))
    }

    @Test fun aHighSSignatureIsTurnedLow() {
        // r = 1, s = n - 1 (high) becomes s = 1.
        val high = Seal.hex("3026020101022100ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632550")
        assertEquals("3006020101020101", Seal.hex(Signer.lowS(high)))
    }
}
