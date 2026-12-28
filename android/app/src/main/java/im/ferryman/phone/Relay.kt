package im.ferryman.phone

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.util.UUID

/**
 * The relay on ferryvps (ADR 0039): how the phone reads asks and sends answers while every
 * home machine is off. Blocking: call off the main thread. Requests are signed with the
 * poll key; the answers themselves with the answer key (see [Signer]).
 */
object Relay {
    const val BASE = "https://relay.ferryman.im"

    /** One ask from a home machine's sealed list. */
    data class Ask(
        val project: String, val id: String, val kind: String, val text: String, val options: List<String>, val askedAt: String,
        /** Ferryman's plain words for it: the title, and the lines under it. Empty when there are none. */
        val title: String = "", val body: String = "",
    )

    private fun request(method: String, path: String, body: ByteArray = ByteArray(0), signed: Boolean = true, limit: Int = Int.MAX_VALUE): Pair<Int, ByteArray> {
        // Each signed request is taken once: a nonce keeps two identical ones apart.
        val full = if (signed) "$path?n=${UUID.randomUUID().toString().replace("-", "")}" else path
        val conn = (URL("$BASE$full").openConnection() as HttpURLConnection).apply {
            connectTimeout = 15_000
            readTimeout = 60_000
            requestMethod = method
        }
        if (signed) {
            val at = System.currentTimeMillis() / 1000
            conn.setRequestProperty("x-ferry-by", Signer.POLL_NAME)
            conn.setRequestProperty("x-ferry-at", at.toString())
            conn.setRequestProperty("x-ferry-signature", Signer.sign(Seal.requestPayload(method, full, body, at), poll = true))
        }
        if (body.isNotEmpty()) {
            conn.doOutput = true
            conn.outputStream.use { it.write(body) }
        }
        val code = conn.responseCode
        val bytes = (if (code in 200..299) conn.inputStream else conn.errorStream)?.let { stream ->
            if (limit == Int.MAX_VALUE) stream.use { it.readBytes() }
            // disconnect, not close: closing would first read the rest.
            else try { head(stream, limit) } finally { conn.disconnect() }
        } ?: ByteArray(0)
        return code to bytes
    }

    private fun head(stream: java.io.InputStream, limit: Int): ByteArray {
        val buf = ByteArray(limit)
        var n = 0
        while (n < limit) { val got = stream.read(buf, n, limit - n); if (got < 0) break; n += got }
        return buf.copyOf(n)
    }

    /** Names and times of the home machines' ask lists: enough to notice something new, no key needed. */
    fun slots(): JSONArray {
        val (code, body) = request("GET", "/v1/asks")
        if (code != 200) throw Api.Refused(code, "The relay said no (code $code).")
        return JSONArray(String(body))
    }

    /** When the newest concierge line and the newest ask came (unix seconds, 0: none). */
    data class News(val chat: Long, val brief: Boolean, val ask: Long)

    /** The readable `news` at the front of a list (relay_sync.rs `News`), or null from an older home. */
    fun parseNews(head: String): News? {
        val found = Regex("""^\{"news":(\{[^{}]*\})""").find(head) ?: return null
        val o = try { JSONObject(found.groupValues[1]) } catch (e: Exception) { return null }
        return News(o.optLong("chat"), o.optBoolean("brief"), o.optLong("ask"))
    }

    /** The newest of what every home machine says. */
    fun newest(all: List<News>): News {
        val chat = all.maxByOrNull { it.chat }
        return News(chat?.chat ?: 0L, chat?.brief ?: false, all.maxOfOrNull { it.ask } ?: 0L)
    }

    /**
     * What is new, with no key that opens anything: works with the app closed. Only the first
     * bytes of each list are read: a list can be a megabyte and this runs every 15 minutes.
     */
    fun news(): News {
        val slots = slots()
        return newest((0 until slots.length()).mapNotNull { n ->
            val (code, head) = request("GET", "/v1/asks/${slots.getJSONObject(n).getString("name")}", limit = 256)
            if (code == 200) parseNews(String(head)) else null
        })
    }

    /** Every home machine's list, opened once per change (a list is fetched again only when its time moved). */
    private val cache = mutableMapOf<String, Pair<Long, JSONObject>>()

    /**
     * Every open ask and the conversation, from every home machine's list.
     * [answered]: what this phone answered, and when (ms).
     */
    fun fetch(xPrivate: ByteArray, answered: Map<String, Long>): Pair<List<Ask>, List<ChatLine>> {
        val slots = slots()
        val lists = mutableListOf<JSONObject>()
        val names = mutableSetOf<String>()
        for (n in 0 until slots.length()) {
            val slot = slots.getJSONObject(n)
            val name = slot.getString("name")
            names += name
            val at = slot.optLong("at")
            val hit = cache[name]?.takeIf { it.first == at && at != 0L }
            if (hit != null) { lists += hit.second; continue }
            val (code, blob) = request("GET", "/v1/asks/$name")
            if (code != 200) continue
            val list = try { JSONObject(String(Seal.open(JSONObject(String(blob)), xPrivate))) } catch (e: Exception) { continue }
            cache[name] = at to list
            lists += list
        }
        cache.keys.retainAll(names)
        return join(lists, answered) to Chat.show(lists.map(Chat::parseLines), emptyList())
    }

    fun asks(xPrivate: ByteArray, answered: Map<String, Long>): List<Ask> = fetch(xPrivate, answered).first

    /**
     * The lists as one. The newest list wins for an ask; one machine saying an ask is settled is
     * enough to drop it (they sync a moment apart); and an ask this phone answered stays away
     * until a list made well after that answer still has it, which means it did not count.
     */
    fun join(lists: List<JSONObject>, answered: Map<String, Long>): List<Ask> {
        val newest = mutableMapOf<String, Pair<String, Ask>>()
        val settled = mutableSetOf<String>()
        for (list in lists) {
            list.optJSONArray("settled")?.let { a -> for (i in 0 until a.length()) settled += a.getString(i) }
            val made = list.optString("made_at")
            val arr = list.getJSONArray("asks")
            for (i in 0 until arr.length()) {
                val o = arr.getJSONObject(i)
                val opts = o.getJSONArray("options")
                val plain = o.optJSONObject("plain")
                val ask = Ask(o.getString("project"), o.getString("id"), o.optString("kind"), o.getString("text"),
                    (0 until opts.length()).map { opts.getString(it) }, o.optString("asked_at"),
                    plain?.optString("title").orEmpty(), plain?.let(::body).orEmpty())
                val key = "${ask.project}/${ask.id}"
                if ((newest[key]?.first ?: "") <= made) newest[key] = made to ask
            }
        }
        return newest.filter { (key, found) ->
            val at = answered[key]
            key !in settled && (at == null || madeAt(found.first) > at + TAKES)
        }.values.map { it.second }.sortedBy { it.askedAt }
    }

    private fun madeAt(made: String): Long = try { java.time.OffsetDateTime.parse(made).toInstant().toEpochMilli() } catch (e: Exception) { 0L }

    /** The lines under the title, as the dashboard writes them. */
    private fun body(plain: JSONObject): String = listOf(
        "" to "what", "If you approve: " to "yes", "If you decline: " to "no", "Ferryman suggests: " to "advice",
    ).mapNotNull { (label, field) -> plain.optString(field).trim().takeIf { it.isNotEmpty() }?.let { label + it } }.joinToString("\n")

    /** How long an answer may take to reach a home machine and leave its next list. */
    private const val TAKES = 10 * 60 * 1000L

    /**
     * An answer to an ask, ready for [post]: signed with the answer key (needs a fingerprint
     * in the last 30 seconds) over what this phone showed, sealed to the home machines.
     */
    fun sign(c: Context, ask: Ask, words: String): ByteArray {
        val shown = Seal.shownHash(ask.id, ask.text, ask.options)
        val at = Seal.nowRfc3339()
        val answer = JSONObject()
            .put("question_id", ask.id)
            .put("project_id", ask.project)
            .put("answer", words)
            .put("by", "josh")
            .put("answered_at", at)
            .put("signed_by", Signer.NAME)
            .put("shown", shown)
            .put("signature", Signer.sign(Seal.answerPayload(ask.id, ask.project, "josh", at, shown, words)))
        val homes = Signer.homeKeys(c)
        if (homes.isEmpty()) throw IllegalStateException("No home machine to send it to: make this phone a signer again.")
        return Seal.seal(JSONObject().put("answer", answer).toString().toByteArray(), homes).toString().toByteArray()
    }

    /** Leave a [sign]ed answer on the relay. */
    fun post(sealed: ByteArray) {
        val (code, _) = request("POST", "/v1/answers", sealed)
        if (code != 201) throw Api.Refused(code, "The relay didn't take the answer (code $code). Try again.")
    }

    /** The newest app build the relay holds, or 0. Public: Android checks the APK's own signature. */
    fun latestVersion(): Int = try {
        val (code, body) = request("GET", "/v1/app/version.json", signed = false)
        if (code == 200) JSONObject(String(body)).optInt("versionCode", 0) else 0
    } catch (e: Exception) {
        0
    }

    fun download(to: File) {
        val conn = URL("$BASE/v1/app/ferryman.apk").openConnection() as HttpURLConnection
        if (conn.responseCode != 200) throw RuntimeException("download: HTTP ${conn.responseCode}")
        conn.inputStream.use { input -> to.outputStream().use { input.copyTo(it) } }
    }
}
