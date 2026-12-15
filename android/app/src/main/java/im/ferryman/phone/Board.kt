package im.ferryman.phone

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.time.LocalDate
import java.time.format.DateTimeFormatter
import java.time.temporal.ChronoUnit
import java.util.Locale

/** One step of a milestone. */
data class Step(val text: String, val done: Boolean)

/** One card: a project's milestone. A law project's card carries its name and place only. */
data class BoardCard(
    val id: String, val project: String, val name: String, val color: String, val kind: String, val topic: String,
    val title: String, val ask: String, val walled: Boolean, val pct: Int?, val done: Int, val total: Int,
    val target: String, val steps: List<Step>, val waiting: List<String>, val goal: String,
    val why: String, val aiRank: Int, val aiColumn: String,
) {
    /** What the card says: the ask in plain words where there is one, else the milestone. */
    val says get() = if (walled) "Law project: kept private" else ask.ifBlank { title }

    /** "was due Dec 9" only where lateness matters (Waiting on you, Doing); a future date is "due Dec 16". */
    fun due(column: String, today: LocalDate = LocalDate.now()): String {
        if (column == "Done") return ""
        val day = try { LocalDate.parse(target) } catch (e: Exception) { return "" }
        val left = ChronoUnit.DAYS.between(today, day)
        val said = day.format(DateTimeFormatter.ofPattern("MMM d", Locale.ENGLISH))
        return when {
            left >= 0 -> "due $said"
            left >= -60 && column in listOf("Waiting on you", "Doing") -> "was due $said"
            else -> ""
        }
    }
}

typealias Order = Map<String, List<String>>

/** The board as the computer sent it: the cards, and Josh's order column by column. */
data class Board(val cards: Map<String, BoardCard>, val order: Order, val missing: String) {
    companion object {
        // "M1a Get seated" -> "Get seated": milestone codes mean nothing to a reader.
        private val CODE = Regex("""^\s*(M\d+[a-z]?|P\d+|Phase \d+|Step \d+|Gate \d+)\s*[.:)\-–]?\s+""", RegexOption.IGNORE_CASE)

        // org.json turns a JSON null into the word "null".
        private fun str(o: JSONObject, k: String) = if (o.isNull(k)) "" else o.optString(k)
        private fun strings(a: JSONArray?) = (0 until (a?.length() ?: 0)).map { a!!.getString(it) }

        /** GET /api/board, or the answer to PUT /api/board/order. */
        fun parse(o: JSONObject): Board {
            val cards = LinkedHashMap<String, BoardCard>()
            val order = LinkedHashMap<String, MutableList<String>>()
            strings(o.optJSONArray("columns")).forEach { order[it] = mutableListOf() }
            val arr = o.optJSONArray("cards") ?: JSONArray()
            for (n in 0 until arr.length()) {
                val c = arr.getJSONObject(n)
                val steps = c.optJSONArray("steps") ?: JSONArray()
                val title = str(c, "title")
                val card = BoardCard(
                    str(c, "id"), str(c, "project"), str(c, "project_short").ifBlank { str(c, "project") }, str(c, "color"),
                    str(c, "kind").ifBlank { "build" }, str(c, "topic"), title.replace(CODE, "").ifBlank { title },
                    str(c, "ask"), c.optBoolean("walled"), if (c.isNull("pct")) null else c.optInt("pct"),
                    c.optInt("done"), c.optInt("total"), str(c, "target"),
                    (0 until steps.length()).map { steps.getJSONObject(it) }.map { Step(str(it, "t"), it.optBoolean("done")) },
                    strings(c.optJSONArray("waiting")), str(c, "goal"), str(c, "why"), c.optInt("suggested_rank"),
                    str(c, "ai_column").ifBlank { str(c, "column") },
                )
                cards[card.id] = card
                order.getOrPut(str(c, "column")) { mutableListOf() }.add(card.id)
            }
            return Board(cards, order, str(o, "missing"))
        }
    }

    fun column(id: String): String = order.entries.firstOrNull { id in it.value }?.key ?: ""

    /** Where [id] sits now, as a change that would put it back. */
    fun whereIs(id: String): Change.Move {
        val col = column(id)
        val ids = order[col].orEmpty()
        val at = ids.indexOf(id)
        return Change.Move(id, col, ids.getOrNull(at - 1), ids.getOrNull(at + 1))
    }

    fun with(changes: List<Change>): Board = copy(order = changes.fold(order) { o, c -> c.on(o) })

    /** Every column in the AI's suggested order; each card stays in its column. */
    fun aiOrder() = Change.Whole(order.mapValues { (_, ids) -> ids.sortedBy { cards[it]?.aiRank ?: Int.MAX_VALUE } })
}

/**
 * One thing Josh did to the order. The phone keeps these until the computer has them and lays
 * them over the computer's newest order, so a move made offline never undoes what he dragged
 * on the PC meanwhile. Applying one twice changes nothing.
 */
sealed interface Change {
    fun on(order: Order): Order
    fun json(): JSONObject

    /** [id] goes to [column], right under the card [above], or else right over the card [below], or else on top. */
    data class Move(val id: String, val column: String, val above: String?, val below: String?) : Change {
        override fun on(order: Order): Order {
            // A card or column the board no longer has: nothing to move.
            if (column !in order || order.values.none { id in it }) return order
            val out = order.mapValues { (_, ids) -> ids - id }.toMutableMap()
            val ids = out.getValue(column).toMutableList()
            val over = above?.let { ids.indexOf(it) } ?: -1
            val under = below?.let { ids.indexOf(it) } ?: -1
            ids.add(if (over >= 0) over + 1 else if (under >= 0) under else 0, id)
            out[column] = ids
            return out
        }

        override fun json(): JSONObject = JSONObject().put("id", id).put("column", column).put("above", above).put("below", below)
    }

    /** A whole order at once (the AI's, or the undo of it). Cards it does not know stay in their column, at the end. */
    data class Whole(val columns: Order) : Change {
        override fun on(order: Order): Order {
            val have = order.values.flatten().toSet()
            val known = columns.values.flatten().toSet()
            return order.mapValues { (col, ids) -> columns[col].orEmpty().filter { it in have } + ids.filter { it !in known } }
        }

        override fun json(): JSONObject = JSONObject().put("columns", orderJson(columns))
    }

    companion object {
        fun orderJson(order: Order) = JSONObject().apply { order.forEach { (c, ids) -> put(c, JSONArray(ids)) } }

        fun parse(o: JSONObject): Change {
            val cols = o.optJSONObject("columns")
            if (cols != null) return Whole(cols.keys().asSequence().associateWith { c ->
                cols.getJSONArray(c).let { a -> (0 until a.length()).map { a.getString(it) } }
            })
            return Move(
                o.getString("id"), o.getString("column"),
                o.optString("above").ifEmpty { null }, o.optString("below").ifEmpty { null },
            )
        }
    }
}

/** What the phone keeps of the board in [dir]: the computer's last answer, and changes it has not had yet. */
class BoardStore(private val dir: File) {
    private val copy = File(dir, "board.json")
    private val waiting = File(dir, "board-changes.json")

    // Written beside, then swapped in: a phone that dies mid-write keeps the old file.
    private fun write(to: File, text: String) {
        val tmp = File(dir, to.name + ".tmp")
        tmp.writeText(text)
        if (!tmp.renameTo(to)) throw java.io.IOException("could not save ${to.name}")
    }

    @Synchronized fun keep(answer: JSONObject) = write(copy, answer.toString())
    @Synchronized fun last(): Board? = try { Board.parse(JSONObject(copy.readText())) } catch (e: Exception) { null }
    fun lastAt(): Long = copy.lastModified()

    @Synchronized fun changes(): List<Change> = try {
        JSONArray(waiting.readText()).let { a -> (0 until a.length()).map { Change.parse(a.getJSONObject(it)) } }
    } catch (e: Exception) {
        emptyList()
    }

    private fun setChanges(c: List<Change>) = write(waiting, JSONArray(c.map { it.json() }).toString())
    @Synchronized fun add(c: Change) = setChanges(changes() + c)

    /** The first [n] reached the computer (or it will never take them). */
    @Synchronized fun sent(n: Int) = setChanges(changes().drop(n))

    @Synchronized fun forget() { copy.delete(); waiting.delete() }

    /**
     * Fetch the newest board and give it every waiting change. Returns the board to show: the
     * computer's, with any change made while this ran still on top. Blocking.
     */
    fun sync(get: () -> JSONObject, put: (Order) -> JSONObject): Board {
        var answer = get()
        val mine = changes()
        if (mine.isNotEmpty()) {
            try {
                answer = put(Board.parse(answer).with(mine).order)
            } catch (e: Api.Refused) {
                // The computer is up and will never take this order: drop it rather than resend forever.
                if (e.code in 400..499) { sent(mine.size); keep(answer) }
                throw e
            }
            sent(mine.size)
        }
        keep(answer)
        return Board.parse(answer).with(changes())
    }

    companion object {
        fun of(c: Context) = BoardStore(c.filesDir)
    }
}
