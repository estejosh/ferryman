package im.ferryman.phone

import org.json.JSONObject
import java.util.Base64

/**
 * The pairing code a computer's dashboard hands the phone, in both shapes it comes in.
 *
 * v1 `ferry1:name:id:unlock:notify` — nothing but the keys. The phone has to guess the
 * computer's address ([Address.FALLBACKS]) and talks to the one official relay.
 *
 * v2 `ferry2:<base64url of a JSON object>` — the same four fields plus "computer", "relay"
 * and "owner", so a phone knows all three the moment it pairs. JSON and not three more
 * colon-separated fields, because an address carries colons of its own
 * (https://beastly.tailbdd0ba.ts.net:8443) and splitting would never come back right.
 *
 * Both pair. A phone paired on v1 keeps working: it has no relay and no owner saved, and
 * [relayOf]/[ownerPrefix] then give it exactly what it used before.
 */
object Pairing {
    /** The relay a code (or an old pairing) that names none is using. */
    const val OFFICIAL_RELAY = "https://relay.ferryman.im"

    /** Said to Josh when a code is not one this app can read. */
    const val UNREADABLE = "Your computer's Ferry gave an answer this app doesn't understand. " +
        "Update Ferry on your computer, then try again."

    /** What a code says. [computer], [relay] and [owner] are empty for a v1 code. */
    data class Code(
        val version: Int,
        val name: String,
        val id: String,
        val unlock: String,
        val notify: String,
        val computer: String = "",
        val relay: String = "",
        val owner: String = "",
    )

    /** [raw] read as a pairing code, or null when it is not one this app understands. */
    fun parse(raw: String?): Code? {
        val s = raw?.trim().orEmpty()
        return when {
            s.startsWith("ferry1:") -> v1(s)
            s.startsWith("ferry2:") -> v2(s)
            else -> null
        }
    }

    private fun v1(s: String): Code? {
        val p = s.split(":")
        // A cut-off or malformed code must not crash the app; it must read as "not a code".
        if (p.size != 5 || p.drop(1).any { it.isEmpty() }) return null
        return Code(1, p[1], p[2], p[3], p[4])
    }

    private fun v2(s: String): Code? {
        val o = try {
            JSONObject(String(Base64.getUrlDecoder().decode(s.removePrefix("ferry2:"))))
        } catch (e: Exception) {
            return null
        }
        val name = o.optString("name")
        val id = o.optString("id")
        val unlock = o.optString("unlock")
        val notify = o.optString("notify")
        if (name.isEmpty() || id.isEmpty() || unlock.isEmpty() || notify.isEmpty()) return null
        return Code(
            2, name, id, unlock, notify,
            // An address the app cannot use is treated as one the code never carried, so a
            // typo on the computer leaves the phone falling back instead of stuck.
            computer = Address.normalize(o.optString("computer")).orEmpty(),
            relay = Address.normalize(o.optString("relay")).orEmpty(),
            owner = owner(o.optString("owner")),
        )
    }

    /** An owner id only counts when it is safe to put in a path; otherwise there is none. */
    private fun owner(raw: String): String {
        val s = raw.trim()
        if (s.isEmpty() || s.length > 64) return ""
        return if (s.all { it.isLetterOrDigit() || it == '-' || it == '_' || it == '.' } && s != "." && s != "..") s else ""
    }

    /**
     * The relay to call. Never blank and always carries its scheme: a blank base turned
     * every call into a relative URL once already ("no protocol: /api/...", 8 Dec).
     */
    fun relayOf(saved: String?): String = Address.normalize(saved) ?: OFFICIAL_RELAY

    /**
     * What goes in front of a relay path. A phone that knows its owner uses that owner's
     * routes (`/v1/o/{owner}/asks`); one paired before v2 has no owner and keeps the plain
     * routes (`/v1/asks`) the relay has always answered.
     */
    fun ownerPrefix(owner: String?): String = owner(owner.orEmpty()).takeIf { it.isNotEmpty() }?.let { "/v1/o/$it" } ?: "/v1"
}
