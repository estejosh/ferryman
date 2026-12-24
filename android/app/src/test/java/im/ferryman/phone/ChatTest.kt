package im.ferryman.phone

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** The chat wire format (PROTOCOL.md): envelope, signed payload, AskList.chat, the 5-minute limit. */
class ChatTest {
    private val phonePrivate = ByteArray(32) { 7 }
    private val phonePublic = "13be4feaeaf204c7fd3358fc9c00721881d174278128227ec674f37f7fe97b6d"
    private val emptySha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    private val helloSha = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"

    @Test fun payloadIsTheDocumentedLines() {
        assertEquals(
            "ferryman-chat-v1\nabc\nphone-josh-poll\n2026-12-14T01:02:03+00:00\n$helloSha\n$emptySha",
            Chat.payload("abc", "phone-josh-poll", "2026-12-14T01:02:03+00:00", "hello", null),
        )
        // Audio is hashed as its decoded bytes.
        val audio = "hello".toByteArray()
        assertTrue(Chat.payload("abc", "b", "t", "", audio).endsWith("\n$helloSha"))
    }

    @Test fun envelopeCarriesTheSignatureAndSealsToHome() {
        var signed = ""
        val audio = ByteArray(10) { it.toByte() }
        val env = Chat.envelope("a".repeat(32), "hi", "2026-12-14T01:02:03+00:00", "phone-josh-poll", audio, 4, true) { signed = it; "3006020101020101" }
        val c = env.getJSONObject("chat")
        assertEquals("3006020101020101", c.getString("signature"))
        assertEquals(Chat.payload("a".repeat(32), "phone-josh-poll", "2026-12-14T01:02:03+00:00", "hi", audio), signed)
        assertEquals("audio/ogg", c.getString("audio_mime"))
        assertEquals(4, c.getInt("duration_s"))
        assertTrue(c.getBoolean("voice_reply"))
        assertTrue(java.util.Arrays.equals(audio, java.util.Base64.getDecoder().decode(c.getString("audio"))))
        assertFalse(env.has("answer")) // never an AnswerEnvelope
        val opened = JSONObject(String(Seal.open(Seal.seal(env.toString().toByteArray(), listOf(phonePublic)), phonePrivate)))
        assertEquals(env.toString(), opened.toString())
    }

    @Test fun textOnlyHasNoAudioFields() {
        val c = Chat.envelope("a".repeat(32), "hi", "t", "b", null, 0, false) { "s" }.getJSONObject("chat")
        assertFalse(c.has("audio")); assertFalse(c.has("duration_s")); assertFalse(c.getBoolean("voice_reply"))
    }

    @Test fun anAskListWithoutChatStillParses() {
        val list = JSONObject("""{"made_at":"2026-12-14T00:00:00+00:00","asks":[{"project":"p","id":"q1","kind":"approval","text":"Go?","options":["Approve","Decline"],"asked_at":"t"}]}""")
        assertEquals(1, Relay.join(listOf(list), emptyMap()).size)
        assertTrue(Chat.parseLines(list).isEmpty())
    }

    @Test fun anAskListWithChatLinesParses() {
        val list = JSONObject("""{"asks":[],"chat":[
          {"who":"josh","text":"hi","at":"2026-12-14T01:00:00+00:00","order":"app-1","state":"read"},
          {"who":"concierge","text":"Shall I?","at":"2026-12-14T01:00:05+00:00","order":"app-1","state":"answered","kind":"draft","duration_s":3,"audio":"AAAA",
           "buttons":[{"label":"Approve","project":"p","question":"q1","answer":"Approve"}]}]}""")
        val lines = Chat.parseLines(list)
        assertEquals(2, lines.size)
        assertTrue(lines[0].mine); assertEquals("read", lines[0].state)
        assertEquals("q1", lines[1].buttons.single().question); assertEquals("AAAA", lines[1].audio)
    }

    @Test fun twoHomesAreOneConversationAndTheFurtherStateWins() {
        val a = ChatLine("josh", "hi", "t1", "app-1", "sent")
        val b = a.copy(state = "answered")
        val reply = ChatLine("concierge", "ok", "t2", "app-1", "notice")
        val shown = Chat.show(listOf(listOf(a, reply), listOf(b, reply)), emptyList())
        assertEquals(listOf("hi", "ok"), shown.map { it.text })
        assertEquals("answered", shown[0].state)
    }

    @Test fun ownUnseenLinesShowUntilHomeListsThemAndKeepTheirSound() {
        val local = ChatLine("josh", "", "t0", "app-9", "waiting", audio = "QQ==", durationS = 2)
        assertEquals(1, Chat.show(listOf(emptyList()), listOf(local)).size)
        val home = ChatLine("josh", "", "t1", "app-9", "read", transcript = "words")
        val shown = Chat.show(listOf(listOf(home)), listOf(local))
        assertEquals(1, shown.size)
        assertEquals("QQ==", shown[0].audio); assertEquals("words", shown[0].transcript)
    }

    @Test fun oneMessageFromTwoHomeMachinesIsOneBubble() {
        // 23 Dec, as the two machines sent it: grouchly from its conversation, beastly from the order.
        val grouchly = listOf(
            ChatLine("josh", "what's going on with hone?", "2026-12-24T02:55:50+00:00", "app-1", "answered"),
            ChatLine("concierge", "Quiet.", "2026-12-24T02:55:56+00:00", "app-1", "answered"),
        )
        val beastly = listOf(ChatLine("josh", "what's going on with hone?", "2026-12-24T02:55:55.373499100+00:00", "app-1", "sent"))
        for (lists in listOf(listOf(grouchly, beastly), listOf(beastly, grouchly))) {
            val shown = Chat.show(lists, emptyList())
            assertEquals(listOf("josh", "concierge"), shown.map { it.who })
            assertEquals("answered", shown[0].state)
        }
        // Really sent twice: two orders, two bubbles.
        assertEquals(2, Chat.show(listOf(beastly, listOf(beastly[0].copy(order = "app-2"))), emptyList()).size)
    }

    @Test fun whatIsNewIsReadWithoutAnyKey() {
        // The front of a list as home writes it (relay_sync.rs AskBlob), cut off mid-way.
        val head = """{"news":{"chat":1766500000,"brief":true,"ask":1766400000},"format":"ferry-seal-v1","slots":[{"to":"ab"""
        assertEquals(Relay.News(1766500000, true, 1766400000), Relay.parseNews(head))
        // An older home machine says nothing, and a sealed list that only mentions it is not news.
        assertEquals(null, Relay.parseNews("""{"format":"ferry-seal-v1","slots":[]}"""))
        assertEquals(null, Relay.parseNews(""))
        // Two machines: the newest line decides whether it is the brief; the newest ask is its own.
        assertEquals(
            Relay.News(30, false, 9),
            Relay.newest(listOf(Relay.News(20, true, 9), Relay.News(30, false, 5))),
        )
        assertEquals(Relay.News(0, false, 0), Relay.newest(emptyList()))
    }

    @Test fun theBrowserCodeMatchesTheWebApp() {
        // Same vector the web app's code() gives: sha256("04abab..:cdcd..") starts 9e81696d.
        val s = "04" + "ab".repeat(64); val x = "cd".repeat(32)
        assertEquals("281 261", Chat.webCode(s, x))
        assertEquals(s to x, Chat.parseWebTicket(" ferry-web-v1:phone-josh-web:${s.uppercase()}:$x \n"))
        assertEquals(null, Chat.parseWebTicket("ferry-web-v1:phone-josh-web:$s:abc"))
        assertEquals(null, Chat.parseWebTicket("hello"))
    }

    @Test fun buttonAnswersKeepTheirCase() {
        val l = Chat.parseLines(JSONObject("""{"chat":[{"who":"concierge","text":"x","at":"t","buttons":[{"label":"Approve","project":"p","question":"q","answer":"send back"}]}]}"""))
        assertEquals("send back", l[0].buttons[0].answer)
    }

    @Test fun theAudioLimitIs360K() {
        assertEquals(368_640, Chat.MAX_AUDIO_BYTES)
    }

    @Test fun voiceNotesAreRefusedPastFiveMinutes() {
        assertFalse(Chat.voiceTooLong(300))
        assertTrue(Chat.voiceTooLong(301))
        assertTrue(Chat.voiceTooLong(6 * 60))
        assertEquals("Voice notes can be at most 5 minutes.", Chat.TOO_LONG)
    }
}
