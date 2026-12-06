package im.ferryman.phone

import org.json.JSONObject
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle

/** GET /api/allowance: how much of each weekly AI allowance is used before it resets. Read-only here. */
data class Allowance(val updated: String, val rows: List<Row>, val burning: Boolean) {
    data class Row(
        val name: String, val usedPct: Double?, val resetsAt: String, val hoursLeft: Double?,
        val status: String, val note: String,
    ) {
        /** "Resets in 5 hours", "Resets in 2 days", or the server's own date when hours are unknown. */
        val resets get() = when {
            hoursLeft == null -> if (resetsAt.isNotBlank()) "Resets ${local(resetsAt)}" else ""
            hoursLeft < 1 -> "Resets within the hour"
            hoursLeft < 48 -> "Resets in ${hoursLeft.toInt()} hour${if (hoursLeft.toInt() == 1) "" else "s"}"
            else -> "Resets in ${(hoursLeft / 24).toInt()} days"
        }
        val left get() = usedPct?.let { (100 - it).coerceIn(0.0, 100.0).toInt() }
    }

    companion object {
        // org.json turns a JSON null into the word "null"; the server sends null for anything unknown.
        private fun str(o: JSONObject, k: String) = if (o.isNull(k)) "" else o.optString(k)

        /** An ISO time from the server as the phone's own short date and time; as sent if it isn't one. */
        fun local(iso: String): String = try {
            DateTimeFormatter.ofLocalizedDateTime(FormatStyle.SHORT).withZone(ZoneId.systemDefault())
                .format(DateTimeFormatter.ISO_OFFSET_DATE_TIME.parse(iso, Instant::from))
        } catch (e: Exception) {
            iso
        }

        /** The server answers null before its first reading: that is "nothing yet", not an error. */
        fun parse(o: JSONObject): Allowance? {
            val arr = o.optJSONArray("allowances") ?: return null
            val rows = (0 until arr.length()).map { arr.getJSONObject(it) }.map {
                Row(
                    str(it, "name").ifBlank { str(it, "id") },
                    it.optDouble("used_pct").takeUnless(Double::isNaN),
                    str(it, "resets_at"),
                    it.optDouble("hours_left").takeUnless(Double::isNaN),
                    str(it, "status").ifBlank { "ok" },
                    str(it, "note"),
                )
            }
            return Allowance(str(o, "updated"), rows, o.optJSONObject("burner")?.optBoolean("running") == true)
        }
    }
}
