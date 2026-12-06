package im.ferryman.phone

import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder

/** The few dashboard calls the app makes itself. Blocking: call off the main thread. */
object Api {
    private fun call(url: String, body: JSONObject?, headers: Map<String, String>): JSONObject {
        val conn = URL(url).openConnection() as HttpURLConnection
        conn.connectTimeout = 15_000
        conn.readTimeout = 30_000
        headers.forEach { (k, v) -> conn.setRequestProperty(k, v) }
        if (body != null) {
            conn.requestMethod = "POST"
            conn.doOutput = true
            conn.setRequestProperty("Content-Type", "application/json")
            conn.outputStream.use { it.write(body.toString().toByteArray()) }
        }
        val code = conn.responseCode
        val text = (if (code in 200..299) conn.inputStream else conn.errorStream)
            ?.bufferedReader()?.use { it.readText() } ?: ""
        if (code !in 200..299) throw RuntimeException(text.ifBlank { "HTTP $code" })
        return if (text.isBlank()) JSONObject() else JSONObject(text)
    }

    private fun session(token: String) = mapOf("x-ferryman-dashboard-token" to token)

    /** Pair this phone with the operator signed in as `token`; returns the pairing code. */
    fun pair(base: String, token: String, label: String): String =
        call("$base/api/auth/device/pair", JSONObject().put("label", label), session(token)).getString("code")

    /** Sign in with the unlock secret; returns a dashboard session token. */
    fun login(base: String, name: String, id: String, unlock: String): String =
        call(
            "$base/api/auth/device/login",
            JSONObject().put("name", name).put("id", id).put("unlock", unlock),
            emptyMap(),
        ).getString("token")

    fun answer(base: String, token: String, project: String, id: String, answer: String) {
        val enc = { s: String -> URLEncoder.encode(s, "UTF-8") }
        call(
            "$base/api/questions/${enc(id)}/answer?project=${enc(project)}",
            JSONObject().put("answer", answer),
            session(token),
        )
    }

    /** What waits for approval, read with the notify secret. */
    fun approvals(base: String, notifyHeader: String) =
        call("$base/api/device/approvals", null, mapOf("x-ferry-device" to notifyHeader))
            .optJSONArray("items")
}
