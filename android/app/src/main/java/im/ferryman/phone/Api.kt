package im.ferryman.phone

import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder

/** The dashboard calls the app makes. Blocking: call off the main thread. */
object Api {
    /** The computer address of the last call, for the Details line. */
    @Volatile var lastAddress: String = ""

    /** "<device id>/<build>": lets the computer show which build each phone runs (Josh, 15 Dec). */
    @Volatile var app: String = ""

    /** No usable computer address: said plainly, and an IOException so the relay can take over. */
    class NoAddress : java.io.IOException(Address.MISSING)

    private fun open(url: String, headers: Map<String, String>, timeout: Int = 15_000): HttpURLConnection =
        (URL(url.also { if (!Address.usable(it)) throw NoAddress() }).also { lastAddress = "${it.protocol}://${it.authority}" }.openConnection() as HttpURLConnection).apply {
            connectTimeout = timeout
            readTimeout = 60_000
            headers.forEach { (k, v) -> setRequestProperty(k, v) }
            if (app.isNotEmpty()) setRequestProperty("x-ferry-app", app)
        }

    private fun call(url: String, body: JSONObject?, headers: Map<String, String>, method: String? = null): JSONObject =
        try {
            callOnce(url, body, headers, method)
        } catch (e: java.net.UnknownHostException) {
            // Tailscale's name lookup on the phone drops for a moment now and then: one more try.
            Thread.sleep(1_000)
            callOnce(url, body, headers, method)
        }

    private fun callOnce(url: String, body: JSONObject?, headers: Map<String, String>, method: String? = null): JSONObject {
        val conn = open(url, headers)
        if (method != null) conn.requestMethod = method
        if (body != null) {
            conn.requestMethod = method ?: "POST"
            conn.doOutput = true
            conn.setRequestProperty("Content-Type", "application/json")
            conn.outputStream.use { it.write(body.toString().toByteArray()) }
        }
        val code = conn.responseCode
        val text = (if (code in 200..299) conn.inputStream else conn.errorStream)
            ?.bufferedReader()?.use { it.readText() } ?: ""
        if (code == 401) throw SignedOut(text.ifBlank { "signed out" })
        if (code !in 200..299) throw Refused(code, plain(code, text))
        return if (text.isBlank() || text.trim() == "null") JSONObject() else JSONObject(text)
    }

    class SignedOut(msg: String) : RuntimeException(msg)

    /** The computer answered, but no. The message is already fit to show a person. */
    class Refused(val code: Int, msg: String) : RuntimeException(msg)

    /** A server reply as one plain sentence: its own `error` line if short and readable, never raw JSON or HTML. */
    fun plain(code: Int, text: String): String {
        val said = (try { JSONObject(text).opt("error") as? String } catch (e: Exception) { null } ?: "").trim()
        if (said.isNotEmpty() && said.length <= 200) return said.replaceFirstChar { it.uppercase() }.let { if (it.endsWith(".")) it else "$it." }
        return when (code) {
            404 -> "Your computer's Ferry doesn't know this yet. Update Ferry on your computer, then try again."
            in 500..599 -> "Your computer hit a problem. Try again in a minute."
            else -> "Your computer said no (code $code). Try again, or email support if it keeps happening."
        }
    }

    private fun session(token: String) = mapOf("x-ferryman-dashboard-token" to token)

    /** Password sign-in, used once, to pair. */
    fun passwordLogin(base: String, name: String, password: String): String =
        call("$base/api/auth/login", JSONObject().put("name", name).put("password", password), emptyMap())
            .getString("token")

    /** Pair this phone with the operator signed in as `token`; returns the pairing code. */
    fun pair(base: String, token: String, label: String): String =
        call("$base/api/auth/device/pair", JSONObject().put("label", label), session(token)).getString("code")

    /** Trade a pairing code shown on the computer for this phone's pairing code. */
    fun claim(base: String, ticket: String, label: String): String =
        call("$base/api/auth/device/claim", JSONObject().put("ticket", ticket).put("label", label), emptyMap()).getString("code")

    /** Fingerprint sign-in with the unlock secret; returns a session token. */
    fun login(base: String, name: String, id: String, unlock: String): String =
        call(
            "$base/api/auth/device/login",
            JSONObject().put("name", name).put("id", id).put("unlock", unlock),
            emptyMap(),
        ).getString("token")

    fun approvals(base: String, token: String): JSONArray =
        call("$base/api/approvals", null, session(token)).optJSONArray("items") ?: JSONArray()

    fun answer(base: String, token: String, project: String, id: String, answer: String) {
        val enc = { s: String -> URLEncoder.encode(s, "UTF-8") }
        call(
            "$base/api/questions/${enc(id)}/answer?project=${enc(project)}",
            JSONObject().put("answer", answer),
            session(token),
        )
    }

    /**
     * Make this phone a signer (ADR 0039): the computer puts its keys on every project Josh
     * masters, delegates to it for 30 days, and returns the relay key list it signed.
     */
    fun makeSigner(base: String, token: String, signerKey: String, pollKey: String, encryptionKey: String): JSONObject =
        call(
            "$base/api/phone/signer",
            JSONObject().put("signer_key", signerKey).put("poll_key", pollKey).put("encryption_key", encryptionKey),
            session(token),
        ).getJSONObject("key_list")

    /**
     * What is missing before this phone can answer every kind of card, PC on or off: renewing
     * it as a signer, and the main computer keeping the key that finishes project setups.
     */
    fun signerGap(base: String, token: String): SignerGap = signerGap(call("$base/api/custody", null, session(token)))

    fun custodyOn(base: String, token: String) {
        call("$base/api/custody/on", JSONObject(), session(token))
    }

    /** Admit a browser (phone-josh-web) to the relay key list; the master's signature is the computer's. */
    fun addBrowser(base: String, token: String, signerKey: String, encryptionKey: String): JSONObject =
        call("$base/api/phone/web", JSONObject().put("signer_key", signerKey).put("encryption_key", encryptionKey), session(token))

    /** Take the browser off the key list again. */
    fun removeBrowser(base: String, token: String) {
        call("$base/api/phone/web", null, session(token), "DELETE")
    }

    /** The leftover-allowance reading; null when the computer has none yet. */
    fun allowance(base: String, token: String): Allowance? = Allowance.parse(call("$base/api/allowance", null, session(token)))

    /** What the fleet could not move by itself (Charon's stuck check). */
    fun stuck(base: String, token: String): JSONObject = call("$base/api/stuck", null, session(token))

    /** Every project's milestones in Josh's order. */
    fun board(base: String, token: String): JSONObject = call("$base/api/board", null, session(token))

    /** Josh's whole order, column by column; the answer is the board as it now stands. */
    fun saveOrder(base: String, token: String, order: Order): JSONObject =
        call("$base/api/board/order", JSONObject().put("columns", Change.orderJson(order)), session(token), "PUT")

    /** What waits for approval, read with the notify secret (background, no fingerprint). */
    fun approvalsForNotify(base: String, notifyHeader: String): JSONArray =
        call("$base/api/device/approvals", null, mapOf("x-ferry-device" to notifyHeader))
            .optJSONArray("items") ?: JSONArray()

    /** The newest app build beastly has: its version code, or 0 when there is none. */
    fun latestVersion(base: String): Int =
        try {
            call("$base/phone/version.json", null, emptyMap()).optInt("versionCode", 0)
        } catch (e: Exception) {
            0
        }

    /** Whether [base] is a Ferry computer: it answers its app's version.json, quickly. */
    fun answers(base: String): Boolean =
        try {
            val conn = open("$base/phone/version.json", emptyMap(), timeout = 5_000).apply { readTimeout = 8_000 }
            conn.responseCode == 200 && JSONObject(conn.inputStream.bufferedReader().use { it.readText() }).has("versionCode")
        } catch (e: Exception) {
            false
        }

    fun download(base: String, to: File) {
        val conn = open("$base/phone/ferry.apk", emptyMap())
        if (conn.responseCode != 200) throw RuntimeException("download: HTTP ${conn.responseCode}")
        conn.inputStream.use { input -> to.outputStream().use { input.copyTo(it) } }
    }
}
