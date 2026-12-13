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
    data class Ask(val project: String, val id: String, val kind: String, val text: String, val options: List<String>, val askedAt: String)

    private fun request(method: String, path: String, body: ByteArray = ByteArray(0), signed: Boolean = true): Pair<Int, ByteArray> {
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
        val bytes = (if (code in 200..299) conn.inputStream else conn.errorStream)?.use { it.readBytes() } ?: ByteArray(0)
        return code to bytes
    }

    /** Names and times of the home machines' ask lists: enough to notice something new, no key needed. */
    fun slots(): JSONArray {
        val (code, body) = request("GET", "/v1/asks")
        if (code != 200) throw Api.Refused(code, "The relay said no (code $code).")
        return JSONArray(String(body))
    }

    /** The asks in one decrypted AskList (`chat` is read by [Chat.parseLines]; absent is fine). */
    fun parseAsks(list: JSONObject): List<Ask> {
        val arr = list.getJSONArray("asks")
        return (0 until arr.length()).map { i ->
            val o = arr.getJSONObject(i)
            val opts = o.getJSONArray("options")
            Ask(o.getString("project"), o.getString("id"), o.optString("kind"), o.getString("text"),
                (0 until opts.length()).map { opts.getString(it) }, o.optString("asked_at"))
        }
    }

    /** Every home machine's list, opened once per change (a list is fetched again only when its time moved). */
    private class Got(val at: Long, val made: String, val asks: List<Ask>, val chat: List<ChatLine>)
    private val cache = mutableMapOf<String, Got>()

    /** Every open ask (the newest list wins for an ask) and the conversation, from every home machine's list. */
    fun fetch(xPrivate: ByteArray): Pair<List<Ask>, List<ChatLine>> {
        val slots = slots()
        val got = mutableListOf<Got>()
        val names = mutableSetOf<String>()
        for (n in 0 until slots.length()) {
            val slot = slots.getJSONObject(n)
            val name = slot.getString("name")
            names += name
            val at = slot.optLong("at")
            val hit = cache[name]?.takeIf { it.at == at && at != 0L }
            if (hit != null) { got += hit; continue }
            val (code, blob) = request("GET", "/v1/asks/$name")
            if (code != 200) continue
            val list = try { JSONObject(String(Seal.open(JSONObject(String(blob)), xPrivate))) } catch (e: Exception) { continue }
            val g = try { Got(at, list.optString("made_at"), parseAsks(list), Chat.parseLines(list)) } catch (e: Exception) { continue }
            cache[name] = g
            got += g
        }
        cache.keys.retainAll(names)
        val newest = mutableMapOf<String, Pair<String, Ask>>()
        for (g in got) for (ask in g.asks) {
            val key = "${ask.project}/${ask.id}"
            if ((newest[key]?.first ?: "") <= g.made) newest[key] = g.made to ask
        }
        return newest.values.map { it.second }.sortedBy { it.askedAt } to Chat.show(got.map { it.chat }, emptyList())
    }

    fun asks(xPrivate: ByteArray): List<Ask> = fetch(xPrivate).first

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
