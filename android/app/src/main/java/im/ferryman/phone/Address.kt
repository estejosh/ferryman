package im.ferryman.phone

import java.net.URI

/**
 * The computer's address. Builds before 5 Dec never saved one (they fell back to beastly's
 * built-in address), so a phone paired then had a blank address once that default went, and
 * every call became a relative URL ("no protocol: /api/auth/device/login", 8 Dec).
 */
object Address {
    /** Tried in order when the saved address is blank or unusable; the first that answers is kept. */
    val FALLBACKS = listOf(
        "https://beastly.tailbdd0ba.ts.net:8443",
        "https://beastly.tailbdd0ba.ts.net",
        "https://grouchly.tailbdd0ba.ts.net",
    )
    // ponytail: no raw tailnet IP (100.122.145.60): its certificate names the ts.net host, which
    // needs a custom SNI socket factory on every call. Add it if MagicDNS ever fails on the phone.

    /** "scheme://host[:port]" if [raw] is an address Ferry can use, else null. */
    fun normalize(raw: String?): String? {
        val s = raw?.trim()?.trimEnd('/').orEmpty()
        if (s.isEmpty() || s.startsWith("/")) return null
        val u = try { URI(if ("://" in s) s else "https://$s") } catch (e: Exception) { return null }
        // A computer's name has dots (beastly.tailbdd0ba.ts.net, 10.0.2.2); "https://" alone does not.
        val host = u.host?.takeIf { '.' in it && !it.startsWith('.') && !it.endsWith('.') } ?: return null
        // https only; plain http just for the emulator's stand-in computer.
        val schemeOk = u.scheme == "https" || (u.scheme == "http" && host == "10.0.2.2")
        if (!schemeOk || !u.path.isNullOrEmpty() || u.query != null || u.fragment != null || u.userInfo != null) return null
        return "${u.scheme}://$host" + if (u.port > 0) ":${u.port}" else ""
    }

    /** The saved address (if usable) first, then the fallbacks, without repeats. */
    fun candidates(saved: String?): List<String> = (listOfNotNull(normalize(saved)) + FALLBACKS).distinct()

    /** The first candidate that [answers]; null when none does. */
    fun find(saved: String?, answers: (String) -> Boolean): String? = candidates(saved).firstOrNull(answers)

    /** A URL is sent only when it starts with a usable address. */
    fun usable(url: String): Boolean {
        val u = try { URI(url) } catch (e: Exception) { return false }
        val base = normalize("${u.scheme}://${u.rawAuthority}") ?: return false
        return u.scheme != null && u.rawAuthority != null && url.startsWith(base)
    }

    const val MISSING = "Ferry doesn't have your computer's address. Tap \"Computer address\" and check it " +
        "(it looks like https://your-computer.ts.net:8443)."
}
