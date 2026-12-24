package im.ferryman.phone

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.security.SecureRandom
import java.time.OffsetDateTime

/** A button on a concierge line: it answers an existing ask, through the fingerprint path. */
data class ChatButton(val label: String, val project: String, val question: String, val answer: String)

/** One line of the conversation (`AskList.chat`, docs: PROTOCOL.md). */
data class ChatLine(
    val who: String, val text: String, val at: String, val order: String = "", val state: String = "",
    val kind: String = "chat", val transcript: String = "", val audio: String? = null, val durationS: Int = 0,
    val buttons: List<ChatButton> = emptyList(),
) {
    val mine get() = who == "josh"
    /**
     * The same line from two home machines is one line. Josh's message is its order: each machine
     * gives it its own time, so by time one message showed twice, "Answered" and "Sent" (23 Dec).
     */
    val key get() = if (mine && order.isNotEmpty()) "$order|$who" else "$order|$who|$at"
}

/** The chat wire format. Pure: no Keystore, no network, so a plain JVM test checks it. */
object Chat {
    const val FORMAT = "ferryman-chat-v1"
    const val MAX_VOICE_S = 300
    // A sealed blob is ~2.7x the audio and the relay takes 1 MB; home refuses more than this.
    const val MAX_AUDIO_BYTES = 360 * 1024
    const val TOO_LONG = "Voice notes can be at most 5 minutes."

    fun voiceTooLong(seconds: Int) = seconds > MAX_VOICE_S

    /** The browser's admit text, `ferry-web-v1:<name>:<P-256 SEC1 hex>:<X25519 hex>`, as (signer, x25519), or null. */
    fun parseWebTicket(text: String): Pair<String, String>? {
        val p = text.trim().split(":")
        if (p.size != 4 || p[0] != "ferry-web-v1" || p[1] != "phone-josh-web") return null
        val signer = p[2].lowercase(); val x = p[3].lowercase()
        val hex = Regex("^[0-9a-f]+$")
        if (signer.length != 130 || !signer.startsWith("04") || x.length != 64 || !hex.matches(signer) || !hex.matches(x)) return null
        return signer to x
    }

    /** The code both screens show for Josh to compare, like "482 913" (same as web/chat/app.js). */
    fun webCode(signer: String, x: String): String {
        val h = Seal.hex(Seal.sha256("$signer:$x".toByteArray(Charsets.UTF_8)))
        val n = (h.substring(0, 8).toLong(16) % 1_000_000).toString().padStart(6, '0')
        return n.substring(0, 3) + " " + n.substring(3)
    }

    fun newId(): String = Seal.hex(ByteArray(16).also { SecureRandom().nextBytes(it) })

    /** What the poll key signs: PROTOCOL.md "Signed payload". */
    fun payload(id: String, by: String, sentAt: String, text: String, audio: ByteArray?) =
        "$FORMAT\n$id\n$by\n$sentAt\n${Seal.hex(Seal.sha256(text.toByteArray(Charsets.UTF_8)))}\n${Seal.hex(Seal.sha256(audio ?: ByteArray(0)))}"

    /** The plaintext envelope `{"chat": {...}}`; [sign] signs the payload (the poll key). */
    fun envelope(
        id: String, text: String, sentAt: String, by: String, audio: ByteArray?, durationS: Int,
        voiceReply: Boolean, sign: (String) -> String,
    ): JSONObject {
        val chat = JSONObject().put("id", id).put("text", text).put("sent_at", sentAt).put("by", by)
        if (audio != null) {
            chat.put("audio", java.util.Base64.getEncoder().encodeToString(audio)).put("audio_mime", "audio/ogg").put("duration_s", durationS)
        }
        chat.put("voice_reply", voiceReply).put("signature", sign(payload(id, by, sentAt, text, audio)))
        return JSONObject().put("chat", chat)
    }

    fun parseLines(list: JSONObject): List<ChatLine> {
        val arr = list.optJSONArray("chat") ?: return emptyList()
        return (0 until arr.length()).mapNotNull { i ->
            val o = arr.optJSONObject(i) ?: return@mapNotNull null
            val b = o.optJSONArray("buttons")
            ChatLine(
                o.optString("who"), o.optString("text"), o.optString("at"), o.optString("order"), o.optString("state"),
                o.optString("kind", "chat"), o.optString("transcript"), o.optString("audio").ifEmpty { null }, o.optInt("duration_s"),
                (0 until (b?.length() ?: 0)).mapNotNull { n ->
                    b!!.optJSONObject(n)?.let { ChatButton(it.optString("label"), it.optString("project"), it.optString("question"), it.optString("answer")) }
                },
            )
        }
    }

    private fun rank(state: String) = when (state) { "answered" -> 3; "read" -> 2; "sent" -> 1; else -> 0 }

    /**
     * The conversation: lines from every home machine's list (one line if two machines hold
     * it, the furthest state winning) plus this phone's own not-yet-seen lines, oldest first.
     */
    fun show(fromHomes: List<List<ChatLine>>, local: List<ChatLine>): List<ChatLine> {
        val byKey = LinkedHashMap<String, ChatLine>()
        for (l in fromHomes.flatten()) {
            val old = byKey[l.key]
            byKey[l.key] = if (old == null) l else {
                val win = if (rank(l.state) > rank(old.state)) l else old
                win.copy(audio = win.audio ?: old.audio ?: l.audio, transcript = win.transcript.ifEmpty { old.transcript.ifEmpty { l.transcript } })
            }
        }
        val localByOrder = local.associateBy { it.order }
        val homeOrders = byKey.values.filter { it.mine }.map { it.order }.toSet()
        // Josh's own voice note keeps its sound on this phone: home never sends it back.
        val merged = byKey.values.map { l -> if (l.mine && l.audio == null) l.copy(audio = localByOrder[l.order]?.audio) else l }
        return (merged + local.filter { it.order !in homeOrders }).sortedBy { it.at }
    }

    /** Concierge lines newer than [since] (RFC 3339), for one notification each. */
    fun fresh(lines: List<ChatLine>, since: String): List<ChatLine> {
        val s = runCatching { OffsetDateTime.parse(since).toInstant() }.getOrNull() ?: return emptyList()
        return lines.filter { !it.mine && it.kind != "notice" && runCatching { OffsetDateTime.parse(it.at).toInstant() > s }.getOrDefault(false) }
    }

    fun stateWords(l: ChatLine) = when (l.state) {
        "waiting" -> "Waiting for a home machine"
        "failed" -> "Not sent: too old"
        "sent" -> "Sent"
        "read" -> "Read"
        "answered" -> "Answered"
        else -> ""
    }
}

/** The key that opens the lists, kept in memory only while the app's process lives (never on disk). */
object ChatKey {
    @Volatile var key: ByteArray? = null
}

/** Josh's sent messages, kept on the phone: the outbox (not yet posted) and a week of what was sent. */
object Outbox {
    private const val DAY_S = 24 * 3600L
    private fun dir(c: Context) = File(c.filesDir, "chat").apply { mkdirs() }
    private fun at(chat: JSONObject) = OffsetDateTime.parse(chat.getString("sent_at")).toEpochSecond()

    fun save(c: Context, env: JSONObject, posted: Boolean = false) {
        val id = env.getJSONObject("chat").getString("id")
        File(dir(c), "$id.json").writeText(JSONObject().put("posted", posted).put("env", env).toString())
    }

    private fun all(c: Context): List<JSONObject> {
        val now = System.currentTimeMillis() / 1000
        return (dir(c).listFiles() ?: emptyArray()).mapNotNull { f ->
            runCatching { JSONObject(f.readText()) }.getOrNull()?.takeIf { now - at(it.getJSONObject("env").getJSONObject("chat")) < 7 * DAY_S || run { f.delete(); false } }
        }
    }

    /** Local lines for the screen: "waiting" until posted, then "sent" until home lists them. */
    fun lines(c: Context): List<ChatLine> {
        val now = System.currentTimeMillis() / 1000
        return all(c).map { f ->
            val o = f.getJSONObject("env").getJSONObject("chat")
            val state = if (f.getBoolean("posted")) "sent" else if (now - at(o) > DAY_S) "failed" else "waiting"
            ChatLine("josh", o.optString("text"), o.getString("sent_at"), "app-${o.getString("id")}", state, "chat",
                audio = o.optString("audio").ifEmpty { null }, durationS = o.optInt("duration_s"))
        }
    }

    /** Post one envelope, sealed to every home machine; false when there is none or the relay is out of reach. */
    fun post(c: Context, env: JSONObject): Boolean {
        val homes = Signer.homeKeys(c)
        if (homes.isEmpty()) return false
        return try {
            Relay.post(Seal.seal(env.toString().toByteArray(), homes).toString().toByteArray()); true
        } catch (e: java.io.IOException) {
            false
        } catch (e: Api.Refused) {
            false
        }
    }

    /** Try everything not yet posted (and not too old for home to take). Idempotent: home files by id. */
    fun flush(c: Context) {
        val now = System.currentTimeMillis() / 1000
        for (f in all(c)) {
            val env = f.getJSONObject("env")
            if (f.getBoolean("posted") || now - at(env.getJSONObject("chat")) > DAY_S - 600) continue
            if (post(c, env)) save(c, env, posted = true)
        }
    }
}
