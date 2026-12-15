package im.ferryman.phone

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PlainTest {
    private fun list(made: String, asks: String, settled: String = "") =
        JSONObject("""{"machine":"m","made_at":"$made","asks":[$asks],"settled":[$settled]}""")
    private val q1 = """{"project":"demo","id":"q1","kind":"ask","text":"versionCode 145","options":["approve"],"asked_at":"2026-12-15T01:00:00Z",
        "plain":{"title":"Demo: send it?","what":"","yes":"Phones update.","no":"Nothing changes.","advice":"Approve."}}"""

    @Test fun anAnsweredCardStaysGone() {
        val early = list("2026-12-15T02:00:00Z", q1)
        assertEquals("Demo: send it?", Relay.join(listOf(early), emptyMap()).single().title)
        // The other computer already knows: its newer or older list settles it.
        assertTrue(Relay.join(listOf(early, list("2026-12-15T01:30:00Z", "", "\"demo/q1\"")), emptyMap()).isEmpty())
        // Answered on this phone: a list from before the answer landed cannot bring it back...
        val at = mapOf("demo/q1" to java.time.Instant.parse("2026-12-15T01:59:00Z").toEpochMilli())
        assertTrue(Relay.join(listOf(early), at).isEmpty())
        // ...but one made well after still has it: the answer never counted, so it is asked again.
        assertEquals(1, Relay.join(listOf(list("2026-12-15T03:00:00.123456Z", q1)), at).size)
    }

    @Test fun aPlainCardReadsAsLabelledParts() {
        val body = Relay.join(listOf(list("2026-12-15T02:00:00Z", q1)), emptyMap()).single().body
        assertEquals(
            listOf("If you approve" to "Phones update.", "If you decline" to "Nothing changes.", "Ferryman suggests" to "Approve."),
            Item("demo", "q1", "t", body, emptyList()).lines,
        )
    }

    @Test fun serverErrorLineIsShownAsASentence() {
        assertEquals("Question already answered.", Api.plain(409, """{"error":"question already answered"}"""))
    }

    @Test fun rawHtmlOrJsonNeverReachesThePerson() {
        val m = Api.plain(502, "<html><body>Bad Gateway</body></html>")
        assertTrue(m, !m.contains("<") && m.startsWith("Your computer"))
        assertTrue(Api.plain(404, "").contains("Update Ferry"))
        assertTrue(Api.plain(418, """{"other":1}""").contains("418"))
    }

    @Test fun allowanceNullMeansNoReadingYet() {
        assertNull(Allowance.parse(JSONObject()))
    }

    @Test fun allowanceRowsHandleMissingAndNullFields() {
        val a = Allowance.parse(
            JSONObject(
                """{"updated":"2026-12-06T10:00:00Z","allowances":[
                  {"id":"claude","name":"Claude Max","used_pct":62.5,"resets_at":"2026-12-07T10:59:00Z","hours_left":5.2,"status":"ok","note":null},
                  {"id":"codex","used_pct":null,"resets_at":null,"hours_left":null,"status":"error","note":"Couldn't sign in"},
                  {"id":"x","hours_left":0.4},{"id":"y","hours_left":72}
                ],"burner":{"running":true,"jobs":[]}}""",
            ),
        )!!
        assertTrue(a.burning)
        val (claude, codex, soon, later) = a.rows
        assertEquals("Claude Max", claude.name)
        assertEquals(37, claude.left)
        assertEquals("Resets in 5 hours", claude.resets)
        assertEquals("", claude.note)
        assertEquals("codex", codex.name)
        assertNull(codex.left)
        assertEquals("", codex.resets)
        assertEquals("error", codex.status)
        assertEquals("Resets within the hour", soon.resets)
        assertEquals("Resets in 3 days", later.resets)
        assertEquals("not a time", Allowance.local("not a time"))
    }
}
